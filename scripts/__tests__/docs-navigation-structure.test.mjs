import { describe, it, expect } from "vitest";
import { readdirSync, readFileSync } from "node:fs";
import {
  ARCHITECTURE_GROUPS,
  BUILD_GROUPS,
  WIND_UTILITY_GROUPS,
  WIND_LEARN_SLUGS,
  WIND_ENTRY_SLUGS,
  COMPATIBILITY_BUCKETS,
  DOCS_CATEGORY_ORDER,
} from "../../docs/src/config/navigation-groups.mjs";
import { WIND_REFERENCE_FAMILIES } from "../../docs/scripts/wind-reference-families.mjs";
import {
  buildEditorialForest,
  buildWindEditorialForest,
  canonicalNavSection,
  chromeCacheKey,
  editorialForestFor,
  resolveNavigationScope,
  sectionForest,
  sidebarDefinitionFor,
} from "../../docs/src/config/navigation-scope.mjs";
import { DOCS_ROUTE_MIGRATIONS } from "../../docs/src/config/route-migrations.mjs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

// The docs importer owns the published zudo-doc graph (the root workspace does
// not resolve it), so resolve the public subpath export from docs/package.json.
const docsRequire = createRequire(new URL("../../docs/package.json", import.meta.url));
// A dynamic import is unavoidable here (resolution goes through docs/); a missing
// docs install must fail loudly with the fix, not as an opaque resolver error.
async function importDocsExport(subpath) {
  try {
    return await import(pathToFileURL(docsRequire.resolve(`@takazudo/zudo-doc/${subpath}`)).href);
  } catch (error) {
    throw new Error(
      `@takazudo/zudo-doc/${subpath} is not resolvable from docs/package.json; the docs ` +
        "workspace must be installed (run `pnpm install` at the repo root): " +
        (error?.message ?? error),
      { cause: error },
    );
  }
}
const {
  broaderSidebarScope,
  buildSidebarNavigation,
  indexSidebarOccurrences,
  sidebarBaselineOpen,
  sidebarInitialExpansion,
  sidebarScopeNodes,
} = await importDocsExport("sidebar-utils");
const { getNavSectionForSlug, getNavSubtree, resolveCategoryOwner } =
  await importDocsExport("nav-scope");

function node(slug, children = []) {
  return {
    slug,
    label: slug,
    href: `/ja/docs/${slug}/`,
    hasPage: true,
    children,
    metadata: { retained: true },
  };
}
describe("documentation navigation contracts", () => {
  it("keeps generated Claude satellite pages in the installed package's Claude section", () => {
    const config = readFileSync("docs/zfb.config.ts", "utf8");
    const headerNav = [...config.matchAll(/categoryMatch: "([^"]+)"/g)].map((match) => ({
      categoryMatch: match[1],
    }));
    expect(headerNav).toContainEqual({ categoryMatch: "claude" });
    const satellites = [
      ["claude-skills", "claude-skills/zfb-wisdom"],
      ["claude-md", "claude-md/root"],
      // Commands are a package contract even when this host has no commands.
      ["claude-commands", "claude-commands/example"],
    ];
    const tree = [
      node("claude"),
      ...satellites.map(([category, article]) => node(category, [node(article)])),
      node("getting-started"),
      node("claude2"),
    ];
    const expected = tree.slice(0, 1 + satellites.length).map((current) => current.slug);
    for (const slug of ["claude", "claude/overview", ...satellites.flat()]) {
      const section = getNavSectionForSlug(slug, headerNav);
      expect(section, slug).toBe("claude");
      expect(getNavSubtree(tree, section, headerNav).map((current) => current.slug)).toEqual(
        expected,
      );
      const { nodes } = buildSidebarNavigation(
        [],
        "en",
        section,
        undefined,
        {},
        () => tree,
        headerNav.map((item) => item.categoryMatch),
      );
      expect(
        nodes.map((current) => current.slug),
        slug,
      ).toEqual(expected);
      for (const [, article] of satellites)
        expect(nodes.flatMap((current) => current.children.map((child) => child.slug))).toContain(
          article,
        );
      // Claude remains native; a host editorial scope must not hide the package regression.
      expect(resolveNavigationScope(slug, canonicalNavSection(slug, section))).toBeUndefined();
    }
    expect(getNavSectionForSlug("claude2/page", headerNav)).toBeUndefined();
  });
  it("separates foo from foo2 and gives the longest explicit satellite matcher ownership", () => {
    const tree = [
      node("foo", [node("foo/page")]),
      node("foo-skills", [node("foo-skills/example")]),
      node("foo-bar", [node("foo-bar/page")]),
      node("foo-bar-skills", [node("foo-bar-skills/example")]),
      node("foo2", [node("foo2/page")]),
      node("unclaimed"),
    ];
    for (const matches of [
      ["foo", "foo-bar"],
      ["foo-bar", "foo"],
    ]) {
      const headerNav = [...matches, "!"].map((categoryMatch) => ({
        categoryMatch,
      }));
      for (const [section, expected] of [
        ["foo", ["foo", "foo-skills"]],
        ["foo-bar", ["foo-bar", "foo-bar-skills"]],
        ["!", ["foo2", "unclaimed"]],
      ]) {
        for (const slug of expected)
          for (const candidate of [slug, `${slug}/page`])
            expect(getNavSectionForSlug(candidate, headerNav), candidate).toBe(section);
        expect(getNavSubtree(tree, section, headerNav).map((current) => current.slug)).toEqual(
          expected,
        );
        const { nodes } = buildSidebarNavigation(
          [],
          "en",
          section,
          undefined,
          {},
          () => tree,
          matches,
        );
        expect(nodes.map((current) => current.slug)).toEqual(expected);
      }
    }
  });
  it("keeps the header order and materialized native indexes synchronized", async () => {
    const config = readFileSync("docs/zfb.config.ts", "utf8");
    expect([...config.matchAll(/categoryMatch: "([^"]+)"/g)].map((match) => match[1])).toEqual(
      DOCS_CATEGORY_ORDER,
    );
    expect(config).not.toContain("deploy-embed");
    expect(config).not.toContain("Migration & guides");
    expect(config).toContain('labelKey: "nav.recipesExamples"');
    expect(config).toContain('"nav.recipesExamples": "Recipes & examples"');
    expect(config).toContain('"nav.recipesExamples": "レシピと実例"');
    const { syncNavigationIndexes, materializeNavigationIndex } =
      await import("../../docs/scripts/sync-navigation-indexes.mjs");
    expect(syncNavigationIndexes(true)).toBe(true);
    expect(() => materializeNavigationIndex("No index", [])).toThrow("exactly one");
    expect(() =>
      materializeNavigationIndex(
        "<CategoryNav categories={[]} /><CategoryNav categories={[]} />",
        [],
      ),
    ).toThrow("exactly one");
  });
  it("assigns every Architecture article and utility family exactly once", () => {
    const architecture = ARCHITECTURE_GROUPS.flatMap((group) => group.members);
    expect(architecture).toHaveLength(15);
    expect(new Set(architecture).size).toBe(15);
    const families = WIND_UTILITY_GROUPS.flatMap((group) =>
      group.members.map((slug) => slug.split("/").at(-1)),
    );
    expect(families.sort()).toEqual(WIND_REFERENCE_FAMILIES.map((family) => family.id).sort());
    expect(new Set(families).size).toBe(48);
    for (const group of WIND_UTILITY_GROUPS) expect(families).not.toContain(group.id);
    expect(WIND_LEARN_SLUGS).toHaveLength(8);
  });
  function nativeWindTree() {
    // URL-shaped native tree: every utility page is a URL child of utilities.
    const utilities = WIND_UTILITY_GROUPS.flatMap((group) => [group.slug, ...group.members]);
    return [
      node("getting-started", [node("getting-started/introduction")]),
      node("zudo-wind", [
        node("zudo-wind/learn"),
        ...WIND_LEARN_SLUGS.map((slug) => node(slug)),
        node(
          "zudo-wind/utilities",
          utilities.map((slug) =>
            slug === "zudo-wind/utilities/background"
              ? node(slug, [node("zudo-wind/utilities/background/unassigned")])
              : node(slug),
          ),
        ),
        node("zudo-wind/compatibility", [node("zudo-wind/compatibility/nested")]),
        node("zudo-wind/coming-from-tailwind"),
      ]),
      node("playground", [node("playground/design-system")]),
    ];
  }
  // The same scope definition and forest docs/src/navigation-chrome.tsx feeds
  // the paired Header/Sidebar (asserted below), resolved by real zudo-doc.
  function windNavigation(slug, tree = nativeWindTree()) {
    const scope = resolveNavigationScope(slug, "zudo-wind");
    return buildSidebarNavigation(
      [],
      "ja",
      "zudo-wind",
      undefined,
      { "zudo-wind": sidebarDefinitionFor(scope) },
      () => editorialForestFor(scope, tree),
      [],
    );
  }
  it("configures the paired Header/Sidebar from the shared scope definition", () => {
    const chrome = readFileSync("docs/src/navigation-chrome.tsx", "utf8");
    expect(chrome).toContain("[scope.navSection]: sidebarDefinitionFor(scope)");
    expect(chrome).toContain("if (scope) return editorialForestFor(scope, tree);");
    // Unscoped sections keep only their own category forest, one cache pair each.
    expect(chrome).toContain("return sectionForest(tree, navSection, (slug: string) =>");
    expect(chrome).toContain("const key = chromeCacheKey(locale, scope, props.navSection);");
    // Deploy gets its tree from its scope like every other section, not a flat override.
    expect(chrome).not.toContain("DEPLOY_SLUGS");
    expect(sidebarDefinitionFor(resolveNavigationScope("zudo-wind/learn", "zudo-wind"))).toEqual({
      items: [{ type: "autogenerated" }],
      initialPath: [0, 0],
      initialPathMode: "node",
    });
  });
  it("rebuilds the complete editorial forest with native metadata and no mutation", () => {
    const tree = nativeWindTree();
    const before = JSON.stringify(tree);
    const [root] = buildWindEditorialForest(tree);
    expect(JSON.stringify(tree)).toBe(before);
    expect(root.slug).toBe("zudo-wind");
    expect(root.children.map((child) => child.slug)).toEqual(WIND_ENTRY_SLUGS);
    const [learn, utilities, compatibility, designSystem] = root.children;
    expect(learn.children.map((child) => child.slug)).toEqual(WIND_LEARN_SLUGS);
    expect(utilities.children.map((child) => child.slug)).toEqual(
      WIND_UTILITY_GROUPS.map((group) => group.slug),
    );
    for (const [index, group] of WIND_UTILITY_GROUPS.entries())
      expect(utilities.children[index].children.map((child) => child.slug)).toEqual(group.members);
    // Members without editorial membership are leaves: native URL descendants
    // (unassigned pages) do not leak in, matching the pre-06R local views.
    expect(compatibility.children).toEqual([]);
    const surfaces = utilities.children.find((child) => child.slug.endsWith("/surfaces-borders"));
    const background = surfaces.children.find((child) => child.slug.endsWith("/background"));
    expect(background.children).toEqual([]);
    const listed = JSON.stringify(root);
    expect(listed).not.toContain("compatibility/nested");
    expect(listed).not.toContain("background/unassigned");
    expect(designSystem.href).toBe("/ja/docs/playground/design-system/");
    const visit = (nodes) => nodes.flatMap((current) => [current, ...visit(current.children)]);
    for (const current of visit([root])) {
      expect(current.href).toBe(`/ja/docs/${current.slug}/`);
      expect(current.metadata.retained).toBe(true);
    }
    expect(() => buildWindEditorialForest([])).toThrow("requires routed node zudo-wind");
  });
  it("keeps editorial ancestry Background → Surfaces & borders → Utility reference → Wind", () => {
    const { navigation } = windNavigation("zudo-wind/utilities/background");
    const occurrences = indexSidebarOccurrences(navigation.roots);
    expect(navigation.roots.map((root) => root.slug)).toEqual(["zudo-wind"]);
    const background = [...occurrences].find(
      ([, current]) => current.slug === "zudo-wind/utilities/background",
    );
    const ancestry = [];
    for (let id = navigation.parents[background[0]]; id; id = navigation.parents[id])
      ancestry.push(occurrences.get(id).slug);
    expect(ancestry).toEqual([
      "zudo-wind/utilities/surfaces-borders",
      "zudo-wind/utilities",
      "zudo-wind",
    ]);
    // The Wind cross-link is a distinct occurrence; the URL tree keeps Playground as its parent.
    const designSystem = [...occurrences].filter(
      ([, current]) => current.slug === "playground/design-system",
    );
    expect(designSystem).toHaveLength(1);
    expect(occurrences.get(navigation.parents[designSystem[0][0]]).slug).toBe("zudo-wind");
    expect(nativeWindTree()[2].children.map((child) => child.slug)).toEqual([
      "playground/design-system",
    ]);
  });
  it("starts each configured view at its linked root and broadens to its real editorial parent", () => {
    const cases = [
      [
        "zudo-wind/utilities/background",
        "zudo-wind/utilities/surfaces-borders",
        ["zudo-wind/utilities", "zudo-wind"],
      ],
      [
        "zudo-wind/utilities/surfaces-borders",
        "zudo-wind/utilities/surfaces-borders",
        ["zudo-wind/utilities", "zudo-wind"],
      ],
      ["zudo-wind/utilities", "zudo-wind/utilities", ["zudo-wind"]],
      ["zudo-wind/learn", "zudo-wind/learn", ["zudo-wind"]],
      [WIND_LEARN_SLUGS[3], "zudo-wind/learn", ["zudo-wind"]],
      ["zudo-wind", "zudo-wind", []],
      ["zudo-wind/compatibility", "zudo-wind", []],
      ["zudo-wind/coming-from-tailwind", "zudo-wind", []],
    ];
    for (const group of WIND_UTILITY_GROUPS)
      cases.push([group.members[0], group.slug, ["zudo-wind/utilities", "zudo-wind"]]);
    const ids = new Set();
    for (const [slug, localRoot, broadens] of cases) {
      const { nodes, navigation } = windNavigation(slug);
      ids.add(navigation.id);
      const occurrences = indexSidebarOccurrences(navigation.roots);
      const scope = resolveNavigationScope(slug, "zudo-wind");
      expect(scope.rootSlug).toBe(localRoot);
      // The linked root appears exactly once, followed by its ordered members.
      expect(nodes).toHaveLength(1);
      const [root] = nodes;
      expect(root.slug).toBe(localRoot);
      expect(root.hasPage).toBe(true);
      expect(root.href).toBe(`/ja/docs/${localRoot}/`);
      expect(root.children.map((current) => current.slug)).toEqual(scope.memberSlugs);
      expect(occurrences.get(root.occurrenceId)).toBe(root);
      // localParentId is the root occurrence's real parent; Wind has none.
      expect(navigation.localParentId).toBe(navigation.parents[root.occurrenceId] ?? undefined);
      if (localRoot === "zudo-wind") expect(navigation).not.toHaveProperty("localParentId");
      // A selected scope equal to the baseline renders the baseline itself.
      expect(sidebarScopeNodes(navigation, nodes, root.occurrenceId)).toEqual(nodes);
      const actual = [];
      for (
        let selected = broaderSidebarScope(navigation, nodes, null);
        selected !== null;
        selected = broaderSidebarScope(navigation, nodes, selected)
      )
        actual.push(occurrences.get(selected).slug);
      expect(actual).toEqual(broadens);
      if (actual.length) expect(actual.at(-1)).toBe("zudo-wind");
    }
    // Coming from Tailwind keeps Wind scope without joining its four entries.
    expect(WIND_ENTRY_SLUGS).not.toContain("zudo-wind/coming-from-tailwind");
    // One editorial context: stored scope survives cross-branch Wind navigation.
    expect(ids.size).toBe(1);
  });
  it("keeps Wind local views compact through the native nearest-index expansion default", () => {
    for (const locale of ["docs", "docs-ja"])
      expect(readFileSync(`docs/src/content/${locale}/zudo-wind/index.mdx`, "utf8")).toMatch(
        /^---\n[\s\S]*?^sidebar_initial_expansion: collapsed$[\s\S]*?^---$/m,
      );
  });
  it("selects all known scopes and preserves unknown-page fallback", () => {
    expect(resolveNavigationScope("zudo-wind/compatibility", "zudo-wind").rootSlug).toBe(
      "zudo-wind",
    );
    expect(resolveNavigationScope("zudo-wind/coming-from-tailwind", "zudo-wind").rootSlug).toBe(
      "zudo-wind",
    );
    for (const slug of WIND_LEARN_SLUGS)
      expect(resolveNavigationScope(slug, "zudo-wind").rootSlug).toBe("zudo-wind/learn");
    for (const group of WIND_UTILITY_GROUPS)
      for (const slug of [group.slug, ...group.members])
        expect(resolveNavigationScope(slug, "zudo-wind").rootSlug).toBe(group.slug);
    expect(resolveNavigationScope("zudo-wind/future-page", "zudo-wind")).toBeUndefined();
    expect(resolveNavigationScope("zudo-wind/utilities/grid", "guides")).toBeUndefined();
  });
  it("records explicit bilingual slash variants for every migration", () => {
    const redirects = readFileSync("docs/public/_redirects", "utf8");
    expect(COMPATIBILITY_BUCKETS).toHaveLength(23);
    for (const prefix of ["/docs", "/ja/docs"])
      for (const [from, to] of Object.entries(DOCS_ROUTE_MIGRATIONS)) {
        const [slug, anchor] = to.split("#");
        for (const slash of ["", "/"])
          expect(redirects).toContain(
            `${prefix}/${from}${slash} ${prefix}/${slug}/${anchor ? "#" + anchor : ""} 301`,
          );
      }
    expect(DOCS_ROUTE_MIGRATIONS["concepts/render-artifacts"]).toBe(
      "architecture/render-artifacts",
    );
    expect(DOCS_ROUTE_MIGRATIONS["concepts/routing"]).toBe("build-with-zfb/pages-routes/routing");
    expect(DOCS_ROUTE_MIGRATIONS["concepts/styling"]).toBe("build-with-zfb/styles-assets/styling");
    expect(DOCS_ROUTE_MIGRATIONS["concepts/plugins"]).toBe(
      "build-with-zfb/extensions-troubleshooting/plugins",
    );
    expect(DOCS_ROUTE_MIGRATIONS["guides/migrating-to-v3"]).toBe("build-with-zfb");
    expect(DOCS_ROUTE_MIGRATIONS["guides/migrating-from-eleventy"]).toBe("build-with-zfb");
    expect(DOCS_ROUTE_MIGRATIONS["guides/migrating-to-v6"]).toBe("architecture/build-engine");
    expect(DOCS_ROUTE_MIGRATIONS["guides/migrating-to-content-view"]).toBe("api/get-collection");
    for (const [from, to] of [
      ["/docs/deploy-embed", "/docs/build-with-zfb/deployment/"],
      ["/docs/deploy-embed/", "/docs/build-with-zfb/deployment/"],
      ["/ja/docs/deploy-embed", "/ja/docs/build-with-zfb/deployment/"],
      ["/docs/guides", "/docs/build-with-zfb/"],
      ["/docs/guides/", "/docs/build-with-zfb/"],
      ["/ja/docs/guides/", "/ja/docs/build-with-zfb/"],
      ["/docs/architecture/pages-content", "/docs/build-with-zfb/pages-routes/"],
      ["/docs/architecture/pages-content/", "/docs/build-with-zfb/pages-routes/"],
      ["/docs/architecture/rendering/", "/docs/build-with-zfb/components-interactivity/"],
      ["/ja/docs/architecture/rendering", "/ja/docs/build-with-zfb/components-interactivity/"],
      ["/docs/guides/examples", "/docs/recipes/examples/"],
      ["/docs/guides/examples/", "/docs/recipes/examples/"],
      ["/ja/docs/guides/examples/", "/ja/docs/recipes/examples/"],
      ["/docs/architecture/routing", "/docs/build-with-zfb/pages-routes/routing/"],
      ["/docs/concepts/routing/", "/docs/build-with-zfb/pages-routes/routing/"],
    ])
      expect(redirects, from).toContain(`${from} ${to} 301`);
  });
  // URL-shaped native tree. Chapter articles nest under their chapter directory.
  // Cross-links (Markdown Features, zudo-wind, the CLI, the first site, and
  // Three ways to run zfb) keep a routed node in their own section.
  function nativeSectionTree(locale = "ja") {
    const at = (slug, children = []) => ({
      ...node(slug, children),
      label: `${locale}:${slug}`,
      href: `${locale === "ja" ? "/ja" : ""}/docs/${slug}/`,
    });
    const architecture = ARCHITECTURE_GROUPS.flatMap((group) => [group.slug, ...group.members]);
    const chapterChildren = (group) =>
      group.members.filter((slug) => slug.startsWith(`${group.slug}/`)).map((slug) => at(slug));
    return [
      at("getting-started", [
        at("getting-started/introduction"),
        at("getting-started/your-first-site"),
      ]),
      at(
        "build-with-zfb",
        BUILD_GROUPS.map((group) => at(group.slug, chapterChildren(group))),
      ),
      at("zudo-wind", [at("zudo-wind/learn"), at("zudo-wind/utilities")]),
      at("api", [at("api/cli")]),
      at(
        "architecture",
        architecture.map((slug) => at(slug)),
      ),
      at("markdown-features", [at("markdown-features/directives")]),
      at("recipes", [at("recipes/examples")]),
    ];
  }
  function sectionNavigation(slug, navSection, locale = "ja", tree = nativeSectionTree(locale)) {
    const scope = resolveNavigationScope(slug, navSection);
    return buildSidebarNavigation(
      [
        {
          id: "architecture/index",
          data: { sidebar_initial_expansion: "collapsed" },
        },
      ],
      locale,
      navSection,
      undefined,
      { [navSection]: sidebarDefinitionFor(scope) },
      () => editorialForestFor(scope, tree),
      [],
    );
  }
  const walk = (nodes) => nodes.flatMap((current) => [current, ...walk(current.children)]);
  it("rebuilds Architecture from its real landing page with two linked groups", () => {
    for (const locale of ["en", "ja"]) {
      const tree = nativeSectionTree(locale);
      const before = JSON.stringify(tree);
      const [root] = buildEditorialForest(tree, "architecture");
      expect(JSON.stringify(tree)).toBe(before);
      expect(root.slug).toBe("architecture");
      expect(root.label).toBe(`${locale}:architecture`);
      expect(root.children.map((group) => group.slug)).toEqual(
        ARCHITECTURE_GROUPS.map((group) => group.slug),
      );
      expect(root.children.map((group) => group.children.length)).toEqual([6, 9]);
      for (const [index, group] of ARCHITECTURE_GROUPS.entries()) {
        const row = root.children[index];
        expect(row.hasPage).toBe(true);
        expect(row.href).toBe(`${locale === "ja" ? "/ja" : ""}/docs/${group.slug}/`);
        expect(row.label).toBe(`${locale}:${group.slug}`);
        expect(row.children.map((child) => child.slug)).toEqual(group.members);
        for (const child of row.children) expect(child.children).toEqual([]);
      }
      const slugs = walk([root]).map((current) => current.slug);
      expect(slugs).toHaveLength(1 + 2 + 15);
      expect(new Set(slugs).size).toBe(slugs.length);
      for (const current of walk([root])) expect(current.metadata.retained).toBe(true);
    }
    expect(() => buildEditorialForest([], "architecture")).toThrow(
      "requires routed node architecture",
    );
    const withoutGroupPage = nativeSectionTree();
    const architectureNode = withoutGroupPage.find((current) => current.slug === "architecture");
    architectureNode.children = architectureNode.children.filter(
      (current) => current.slug !== "architecture/build-runtime",
    );
    expect(() => buildEditorialForest(withoutGroupPage, "architecture")).toThrow(
      "requires routed node architecture/build-runtime",
    );
    expect(() => buildEditorialForest([], "recipes")).toThrow(
      "No editorial navigation for recipes",
    );
  });
  it("shows Architecture's two groups as peers, rooted at the real landing page", () => {
    const ids = new Set();
    const articles = ARCHITECTURE_GROUPS.flatMap((group) => [group.slug, ...group.members]);
    for (const slug of articles) {
      const { nodes, navigation } = sectionNavigation(slug, "architecture");
      ids.add(navigation.id);
      expect(nodes.map((current) => current.slug)).toEqual(
        ARCHITECTURE_GROUPS.map((group) => group.slug),
      );
      expect(navigation.roots.map((current) => current.slug)).toEqual(["architecture"]);
      const occurrences = indexSidebarOccurrences(navigation.roots);
      const broader = broaderSidebarScope(navigation, nodes, null);
      expect(occurrences.get(broader).slug).toBe("architecture");
      expect(sidebarScopeNodes(navigation, nodes, broader)).toEqual(navigation.roots);
      expect(broaderSidebarScope(navigation, nodes, broader)).toBeNull();
      expect(navigation.localParentId).toBe(broader);
      expect(navigation.initialExpansion).toEqual({
        architecture: "collapsed",
      });
      const mode = sidebarInitialExpansion(navigation, slug);
      expect(mode).toBe("collapsed");
      expect(nodes.map((group) => sidebarBaselineOpen(group, mode, slug))).toEqual(
        ARCHITECTURE_GROUPS.map((group) => group.slug === slug || group.members.includes(slug)),
      );
    }
    const overview = sectionNavigation("architecture", "architecture");
    expect(overview.nodes).toHaveLength(1);
    expect(overview.nodes[0].slug).toBe("architecture");
    expect(overview.nodes[0].children).toHaveLength(2);
    expect(overview.navigation).not.toHaveProperty("localParentId");
    expect(broaderSidebarScope(overview.navigation, overview.nodes, null)).toBeNull();
    const overviewMode = sidebarInitialExpansion(overview.navigation, "architecture");
    expect(sidebarBaselineOpen(overview.nodes[0], overviewMode, "architecture")).toBe(true);
    for (const group of overview.nodes[0].children)
      expect(sidebarBaselineOpen(group, overviewMode, "architecture")).toBe(false);
    ids.add(overview.navigation.id);
    expect(ids.size).toBe(1);
  });
  it("gives Build with zfb seven linked groups and leaf cross-links", () => {
    for (const locale of ["en", "ja"]) {
      const tree = nativeSectionTree(locale);
      const before = JSON.stringify(tree);
      for (const slug of [
        "build-with-zfb",
        "build-with-zfb/pages-routes",
        "build-with-zfb/extensions-troubleshooting/troubleshooting",
        "build-with-zfb/deployment",
      ]) {
        const { nodes, navigation } = sectionNavigation(slug, "build-with-zfb", locale, tree);
        expect(JSON.stringify(tree)).toBe(before);
        expect(nodes).toHaveLength(1);
        const [root] = nodes;
        expect(root.slug).toBe("build-with-zfb");
        expect(root.href).toBe(`${locale === "ja" ? "/ja" : ""}/docs/build-with-zfb/`);
        expect(root.children.map((group) => group.slug)).toEqual(
          BUILD_GROUPS.map((group) => group.slug),
        );
        for (const [index, group] of BUILD_GROUPS.entries()) {
          expect(root.children[index].hasPage).toBe(true);
          expect(root.children[index].children.map((child) => child.slug)).toEqual(group.members);
        }
        const occurrences = walk(nodes).map((current) => current.slug);
        expect(
          occurrences.filter(
            (current) => current === "build-with-zfb/extensions-troubleshooting/troubleshooting",
          ),
        ).toHaveLength(1);
        for (const group of BUILD_GROUPS)
          expect(occurrences.filter((current) => current === group.slug)).toHaveLength(1);
        for (const leaf of [
          "markdown-features",
          "zudo-wind",
          "api/cli",
          "getting-started/your-first-site",
          "architecture/three-ways-to-run-zfb",
          "build-with-zfb/pages-routes/routing",
        ])
          expect(walk(nodes).find((current) => current.slug === leaf).children).toEqual([]);
        expect(occurrences).not.toContain("markdown-features/directives");
        expect(occurrences).not.toContain("zudo-wind/learn");
        expect(occurrences).not.toContain("deploy-embed");
        expect(broaderSidebarScope(navigation, nodes, null)).toBeNull();
      }
    }
  });
  it("keeps deployment inside Build and Three ways owned by Architecture", () => {
    const deployment = BUILD_GROUPS.find((group) => group.id === "deployment");
    expect(deployment.members[0]).toBe("architecture/three-ways-to-run-zfb");
    expect(deployment.members.slice(1)).toEqual([
      "build-with-zfb/deployment/ssr-and-cloudflare-bindings",
      "build-with-zfb/deployment/desktop-deployment",
      "build-with-zfb/deployment/embed-as-library",
    ]);
    for (const linked of ["build-with-zfb", "architecture", undefined]) {
      const section = canonicalNavSection("architecture/three-ways-to-run-zfb", linked);
      expect(section).toBe("architecture");
      expect(resolveNavigationScope("architecture/three-ways-to-run-zfb", section).id).toBe(
        "architecture",
      );
    }
    expect(
      resolveNavigationScope("architecture/three-ways-to-run-zfb", "build-with-zfb"),
    ).toBeUndefined();
    for (const slug of deployment.members.slice(1))
      for (const linked of ["build-with-zfb", "guides", undefined])
        expect(canonicalNavSection(slug, linked)).toBe("build-with-zfb");
    expect(
      resolveNavigationScope("build-with-zfb/deployment/future", "build-with-zfb"),
    ).toBeUndefined();
    expect(resolveNavigationScope("deploy-embed", "deploy-embed")).toBeUndefined();
  });
  it("keeps native category sections to their own forest with no Broaden to the full site", () => {
    const owners = ["getting-started", "recipes", "markdown-features", "claude"];
    const ownerOf = (slug) => resolveCategoryOwner(slug, owners);
    const tree = [
      ...nativeSectionTree(),
      node("claude", [node("claude/overview")]),
      node("claude-skills", [node("claude-skills/zfb-wisdom")]),
    ];
    const before = JSON.stringify(tree);
    for (const [navSection, slugs] of [
      ["markdown-features", ["markdown-features", "markdown-features/directives"]],
      ["recipes", ["recipes", "recipes/examples"]],
      ["claude", ["claude", "claude-skills/zfb-wisdom"]],
    ]) {
      const forest = sectionForest(tree, navSection, ownerOf);
      expect(forest.map((root) => ownerOf(root.slug))).toEqual(forest.map(() => navSection));
      for (const slug of slugs) {
        const { nodes, navigation } = buildSidebarNavigation(
          [],
          "ja",
          navSection,
          undefined,
          {},
          () => forest,
          owners,
        );
        expect(navigation.roots.map((root) => root.slug)).toEqual(forest.map((root) => root.slug));
        expect(nodes.map((root) => root.slug)).toEqual(forest.map((root) => root.slug));
        expect(
          walk(nodes).some((current) => current.slug === slug),
          slug,
        ).toBe(true);
        expect(broaderSidebarScope(navigation, nodes, null)).toBeNull();
      }
    }
    expect(sectionForest(tree, "claude", ownerOf).map((root) => root.slug)).toEqual([
      "claude",
      "claude-skills",
    ]);
    expect(sectionForest(tree, undefined, ownerOf)).toBe(tree);
    expect(sectionForest(tree, "unknown", ownerOf)).toBe(tree);
    expect(JSON.stringify(tree)).toBe(before);
  });
  it("keeps primary ownership on the page URL, not the link that reached it", () => {
    for (const group of ARCHITECTURE_GROUPS)
      for (const slug of [group.slug, ...group.members])
        for (const linked of ["architecture", "build-with-zfb", "deploy-embed", undefined])
          expect(canonicalNavSection(slug, linked)).toBe("architecture");
    expect(canonicalNavSection("architecture", "architecture")).toBe("architecture");
    expect(canonicalNavSection("architecture/three-ways-to-run-zfb", "build-with-zfb")).toBe(
      "architecture",
    );
    const routing = "build-with-zfb/pages-routes/routing";
    for (const linked of ["architecture", "build-with-zfb", "guides", undefined])
      expect(canonicalNavSection(routing, linked)).toBe("build-with-zfb");
    expect(canonicalNavSection("api/cli", "build-with-zfb")).toBe("api");
    expect(canonicalNavSection("getting-started/your-first-site", "build-with-zfb")).toBe(
      "getting-started",
    );
    expect(canonicalNavSection("markdown-features", "build-with-zfb")).toBe("markdown-features");
    expect(canonicalNavSection("zudo-wind/learn", "build-with-zfb")).toBe("zudo-wind");
    expect(resolveNavigationScope("api/cli", "build-with-zfb")).toBeUndefined();
    expect(resolveNavigationScope(routing, "build-with-zfb").id).toBe("build");
  });
  it("gives every distinct editorial forest and baseline its own chrome cache key", () => {
    const cases = [
      ["architecture", "architecture"],
      ["architecture/build-pipeline", "architecture"],
      ["build-with-zfb", "build-with-zfb"],
      ["build-with-zfb/extensions-troubleshooting/troubleshooting", "build-with-zfb"],
      ["zudo-wind", "zudo-wind"],
      ["zudo-wind/learn", "zudo-wind"],
      ["build-with-zfb/deployment/ssr-and-cloudflare-bindings", "guides"],
      ["architecture/three-ways-to-run-zfb", "build-with-zfb"],
      ["getting-started/introduction", "getting-started"],
      ["api/cli", "build-with-zfb"],
    ];
    const byKey = new Map();
    for (const [slug, navSection] of cases) {
      const scope = resolveNavigationScope(slug, canonicalNavSection(slug, navSection));
      const section = canonicalNavSection(slug, navSection);
      const identity = scope
        ? JSON.stringify([scope.navSection, scope.editorialRootSlug, sidebarDefinitionFor(scope)])
        : JSON.stringify(["native", section]);
      const key = chromeCacheKey("en", scope, section);
      if (byKey.has(key)) expect(byKey.get(key)).toBe(identity);
      byKey.set(key, identity);
    }
    expect(new Set(byKey.values()).size).toBe(byKey.size);
    expect([...byKey.keys()]).toEqual([
      "en:architecture-overview",
      "en:architecture",
      "en:build",
      "en:wind",
      "en:wind-learn",
      "en:native:getting-started",
      "en:native:api",
    ]);
    expect([...byKey.keys()]).not.toContain("en:deploy");
    expect(chromeCacheKey("ja", undefined, "recipes")).not.toBe(
      chromeCacheKey("en", undefined, "recipes"),
    );
    expect(resolveNavigationScope("architecture/future", "architecture")).toBeUndefined();
    expect(resolveNavigationScope("build-with-zfb/future", "build-with-zfb")).toBeUndefined();
  });
  it("keeps Architecture views compact through the native nearest-index expansion default", () => {
    for (const locale of ["docs", "docs-ja"])
      expect(readFileSync(`docs/src/content/${locale}/architecture/index.mdx`, "utf8")).toMatch(
        /^---\n[\s\S]*?^sidebar_initial_expansion: collapsed$[\s\S]*?^---$/m,
      );
  });
  it("resolves every Architecture and Build page to an editorial scope", () => {
    function collect(dir, prefix) {
      const slugs = [];
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        if (entry.isDirectory())
          slugs.push(...collect(`${dir}/${entry.name}`, `${prefix}/${entry.name}`));
        else if (entry.name.endsWith(".mdx"))
          slugs.push(`${prefix}/${entry.name.replace(/\.mdx$/, "")}`.replace(/\/index$/, ""));
      }
      return slugs;
    }
    for (const locale of ["docs", "docs-ja"])
      for (const section of ["architecture", "build-with-zfb"])
        for (const slug of collect(`docs/src/content/${locale}/${section}`, section))
          expect(resolveNavigationScope(slug, section), `${locale}/${slug}`).toBeDefined();
    const scopes = [
      ...WIND_LEARN_SLUGS,
      ...WIND_UTILITY_GROUPS.map((group) => group.slug),
      "zudo-wind",
      "zudo-wind/utilities",
    ].map((slug) => resolveNavigationScope(slug, "zudo-wind"));
    scopes.push(
      resolveNavigationScope("architecture", "architecture"),
      resolveNavigationScope("architecture/build-pipeline", "architecture"),
      resolveNavigationScope("build-with-zfb", "build-with-zfb"),
      resolveNavigationScope("build-with-zfb/pages-routes/routing", "build-with-zfb"),
      resolveNavigationScope("build-with-zfb/deployment/desktop-deployment", "build-with-zfb"),
      resolveNavigationScope("architecture/three-ways-to-run-zfb", "architecture"),
    );
    const byId = new Map(scopes.map((scope) => [scope.id, scope]));
    for (const scope of scopes) expect(byId.get(scope.id)).toBe(scope);
    expect(byId.size).toBe(new Set(scopes).size);
  });
});
