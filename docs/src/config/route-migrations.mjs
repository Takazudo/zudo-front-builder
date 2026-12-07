import { COMPATIBILITY_BUCKETS } from "./navigation-groups.mjs";

// Frozen from the pre-move snapshot
// (docs/src/content/docs/_ownership-reorg/pre-move-snapshot.json routeMigrations).
// concepts/* stays listed even though those articles are no longer Architecture
// group members. Do not regenerate this map from ARCHITECTURE_GROUPS.
// Targets whose old page moved point at the final URL, so concepts/*, Eleventy
// and v3 do not chain. v6 and content-view stay on their snapshot targets.
// Compatibility buckets stay generated from COMPATIBILITY_BUCKETS.
const FROZEN_ROUTE_MIGRATIONS = {
  install: "getting-started/installation",
  "install/node-free": "getting-started/installation",
  concepts: "architecture",
  "guides/migrating-from-eleventy": "build-with-zfb",
  "guides/migrating-to-v3": "build-with-zfb",
  "guides/migrating-to-v6": "architecture/build-engine",
  "guides/migrating-to-content-view": "api/get-collection",
  "concepts/architecture-overview": "architecture/architecture-overview",
  "concepts/choosing-zfb": "architecture/choosing-zfb",
  "concepts/three-ways-to-run-zfb": "architecture/three-ways-to-run-zfb",
  "concepts/design-philosophy": "architecture/design-philosophy",
  "concepts/engine-vs-framework": "architecture/engine-vs-framework",
  "concepts/routing": "build-with-zfb/pages-routes/routing",
  "concepts/dynamic-routes": "build-with-zfb/pages-routes/dynamic-routes",
  "concepts/frontmatter": "build-with-zfb/content-data/frontmatter",
  "concepts/md-html-pages": "build-with-zfb/pages-routes/md-html-pages",
  "concepts/content-collections": "build-with-zfb/content-data/content-collections",
  "concepts/data": "build-with-zfb/content-data/data",
  "concepts/non-html-pages": "build-with-zfb/pages-routes/non-html-pages",
  "concepts/mdx-components": "build-with-zfb/components-interactivity/mdx-components",
  "concepts/custom-directives": "build-with-zfb/extensions-troubleshooting/custom-directives",
  "concepts/styling": "build-with-zfb/styles-assets/styling",
  "concepts/static-assets": "build-with-zfb/styles-assets/static-assets",
  "concepts/islands": "build-with-zfb/components-interactivity/islands",
  "concepts/client-side-routing": "build-with-zfb/components-interactivity/client-side-routing",
  "concepts/plugins": "build-with-zfb/extensions-troubleshooting/plugins",
  "concepts/build-pipeline": "architecture/build-pipeline",
  "concepts/render-artifacts": "architecture/render-artifacts",
  "concepts/incremental-rebuild": "architecture/incremental-rebuild",
  "concepts/dev-mode-lifecycle": "architecture/dev-mode-lifecycle",
  "concepts/ssr-on-a-worker": "architecture/ssr-on-a-worker",
};

export const DOCS_ROUTE_MIGRATIONS = Object.freeze({
  ...FROZEN_ROUTE_MIGRATIONS,
  ...Object.fromEntries(
    COMPATIBILITY_BUCKETS.map((bucket) => [
      `zudo-wind/compatibility/${bucket}`,
      `zudo-wind/compatibility#compat-${bucket}`,
    ]),
  ),
});

export function migratedDocSlug(slug) {
  return DOCS_ROUTE_MIGRATIONS[slug] ?? slug;
}

export function migratedBuiltRoute(route) {
  const match = route.match(/^(ja\/)?docs\/(.+)\/index\.html$/);
  if (!match) return route;
  const destination = migratedDocSlug(match[2]).split("#")[0];
  return `${match[1] ?? ""}docs/${destination}/index.html`;
}
