// Build-time Island wrapper for the owned zudo-react runtime.
import { ownedIslandBoundary } from "./island-boundary.js";
import type { Child, Description } from "./zudo-react/description.js";
import { DEFAULT_WHEN, type When } from "./types.js";

export { resolveWhen } from "./types.js";
export const HYDRATE_MARKER_ATTR = "data-zfb-island";
export const SKIP_SSR_MARKER_ATTR = "data-zfb-island-skip-ssr";

export interface IslandProps {
  when?: When;
  media?: string;
  ssrFallback?: Child;
  /** Stable key for preserving this island root across client-side navigation. */
  persist?: string;
  /** Keep the original props and state when the key matches (default: refresh changed props). */
  persistProps?: boolean;
  /** JSX erases the tag kind; the boundary checks for one function component at runtime. */
  children?: Description;
}

export type IslandElement = Description;

export function Island(props: IslandProps): IslandElement {
  return ownedIslandBoundary(
    props.children,
    props.ssrFallback,
    props.when ?? DEFAULT_WHEN,
    resolveMedia(props),
    props.persist,
    props.persistProps,
  );
}

// #5280: a `when` typo or `when="media"` without a query reaches the
// renderer, which fails the page with ZR_ISLAND_WHEN. zfb 10.1.0 turned
// both into "load" without a word in the build.
function resolveMedia(props: IslandProps): string | undefined {
  const { when, media } = props;
  if (when === "media") return media;
  if (media) {
    if (typeof process !== "undefined" && process.env && process.env["NODE_ENV"] !== "production") {
      // eslint-disable-next-line no-console
      console.warn(
        `[zfb] The \`media\` prop is only used when \`when="media"\`. ` +
          `Current when="${when ?? DEFAULT_WHEN}" — \`media\` will be ignored.`,
      );
    }
  }
  return undefined;
}
