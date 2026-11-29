import type { PageContext } from "@takazudo/zfb/content";
import { routeContext } from "virtual:zudo-doc-route-context";
import type { RouteContextPayload } from "@takazudo/zudo-doc/route-context";
import { createChromeLoader } from "@takazudo/zudo-doc/chrome";
import { prepareHomeData } from "@takazudo/zudo-doc/home-page";
import { chromeBindings } from "virtual:zudo-doc-chrome-bindings";
import "../src/chrome-bindings";

const payload = routeContext as unknown as RouteContextPayload;
const { settings } = payload;
const loadPage = createChromeLoader(payload, chromeBindings);
export const frontmatter = { title: "Home" };
export function paths() {
  return Object.keys(settings.locales).map((locale) => ({
    params: { locale },
    props: { locale },
  }));
}
export default async function LocaleHome(
  { params }: { params: { locale: string } },
  { content }: PageContext,
) {
  const { locale } = params;
  const { routeCtx, chrome } = await loadPage(content);
  const filtered = prepareHomeData(routeCtx, locale);
  // Keep native home rendering and URL policy. Include EN-only compact links,
  // while retaining the locale-filtered tag inventory used by native tag routes.
  const navigation = prepareHomeData(routeCtx, locale, {
    navSourceOptions: { applyDefaultLocaleOnlyFilter: false, keepUnlisted: true },
  });
  return (
    <chrome.HomePageView
      {...navigation}
      locale={locale}
      tags={filtered.tags}
      tagCount={filtered.tagCount}
      wide={settings.home?.wide ?? false}
    />
  );
}
