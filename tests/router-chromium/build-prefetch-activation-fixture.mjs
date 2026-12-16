// Generates pages whose <head> is the server-rendered `<ClientRouter />` output
// and whose only router script is the activation shim (`/dist/client-router.js`),
// the module the islands bundler auto-injects on a built site (#5131). No page
// calls `prefetchInit()` by hand, so prefetch must be activated by the shim.
import { writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

// The runtime dist imports `@takazudo/zfb/zudo-react/*`, whose workspace exports
// point at TypeScript sources; resolve them to the built SDK instead, as the
// browser importmap below does.
export async function buildPrefetchActivation({
  renderToString,
  jsx,
  Fragment,
  fixture,
  repoRoot,
}) {
  const zfbDist = pathToFileURL(join(repoRoot, "packages", "zfb", "dist")).href;
  registerHooks({
    resolve(specifier, context, nextResolve) {
      if (specifier === "@takazudo/zfb/zudo-react") {
        return nextResolve(`${zfbDist}/zudo-react/index.js`, context);
      }
      if (specifier.startsWith("@takazudo/zfb/zudo-react/")) {
        const rest = specifier.slice("@takazudo/zfb/zudo-react/".length);
        return nextResolve(`${zfbDist}/zudo-react/${rest}.js`, context);
      }
      return nextResolve(specifier, context);
    },
  });
  const { ClientRouter } = await import(
    pathToFileURL(join(repoRoot, "packages", "zfb-runtime", "dist", "client-router-component.js"))
      .href
  );

  const pages = {
    // `<ClientRouter prefetchAll />`: a link with no attribute prefetches on hover.
    all: { props: { prefetchAll: true }, attr: "" },
    // `<ClientRouter />`: an explicit per-link strategy prefetches on hover.
    attr: { props: {}, attr: ' data-zfb-prefetch="hover"' },
  };
  for (const [name, { props, attr }] of Object.entries(pages)) {
    const head = renderToString(jsx(Fragment, { children: ClientRouter(props) }));
    writeFileSync(
      join(fixture, `real-islands-prefetch-${name}.html`),
      `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>prefetch activation ${name}</title>
<link rel="icon" href="data:,">
${head}
<script type="importmap">{"imports":{"@takazudo/zfb/runtime":"/zfb-dist/runtime.js","@takazudo/zfb/zudo-react":"/zfb-dist/zudo-react/index.js","@takazudo/zfb/zudo-react/jsx-runtime":"/zfb-dist/zudo-react/jsx-runtime.js"}}</script>
</head><body><h1>prefetch activation ${name}</h1>
<p><a id="prefetch-link" href="/pf-activation-${name}"${attr} style="display:inline-block;padding:8px">target</a></p>
<p id="elsewhere" style="margin-top:200px">elsewhere</p>
<script type="module" src="/dist/client-router.js"></script></body></html>`,
    );
  }
}
