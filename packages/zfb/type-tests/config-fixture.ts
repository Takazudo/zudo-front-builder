/**
 * Config type fixture.
 *
 * Compiled by `tsc -p tsconfig.config-fixture.json` through the package's
 * type-test include. Keep this file compile-only; it proves config
 * helper types reject invalid shapes without adding runtime test code.
 */

import { defineConfig } from "../src/config.js";

export const bundleInlineLoadersAndRawDefines = defineConfig({
  bundle: {
    loaders: {
      ".txt": "text",
      ".bin": "binary",
    },
    define: {
      __APP_NAME__: '"zfb"',
      __FEATURE_ENABLED__: "true",
    },
  },
});

// @ts-expect-error the framework selector was removed; zfb uses zudo-react.
export const removedFramework = defineConfig({ framework: "zudo-react" });

export const bundleRejectsAssetEmittingLoaders = defineConfig({
  bundle: {
    loaders: {
      // @ts-expect-error `file` emits a sibling asset and is not supported.
      ".png": "file",
    },
  },
});

export const windAcceptsFullConfiguration = defineConfig({
  wind: {
    spec: 1,
    reset: "none",
    defaultTransitionTimingFunction: "cubic-bezier(0.2, 0, 0, 1)",
    tokens: {
      spacingUnit: "0.25rem",
      colors: { panel: "var(--project-panel)" },
      fontSizes: { small: { size: "0.875rem", lineHeight: "1.25rem" } },
      easings: { gentle: "ease-in-out" },
      blurs: { soft: "4px" },
      dropShadows: { soft: "0 1px 3px black" },
      animations: {
        spin: "spin 1s linear infinite",
        ping: "ping 1s ease-out infinite",
        pulse: "pulse 2s ease-in-out infinite",
        bounce: "bounce 1s ease-in-out infinite",
      },
      keyframes: {
        spin: { to: { transform: "rotate(360deg)" } },
        ping: { "75%, 100%": { transform: "scale(2)", opacity: "0" } },
        pulse: { "50%": { opacity: "0.5" } },
        bounce: {
          "0%, 100%": { transform: "translateY(-25%)" },
          "50%": { transform: "translateY(0)" },
        },
      },
    },
    breakpoints: { sm: { minWidthPx: 640 } },
    dark: { attribute: "data-theme", value: "dark" },
    safelist: { app: ["sm:hover:bg-panel", "rounded"] },
    authoredClasses: { prose: true },
    strict: true,
    manifests: { widgets: { path: "@example/widgets/wind.json" } },
    sources: { exclude: ["src/**/__tests__/**"], packageRoots: ["@example/widgets"] },
    utilities: { placement: "before-authored" },
  },
});

export const windCanBeDisabled = defineConfig({ wind: false });

export const windRejectsUnsupportedSpec = defineConfig({
  // @ts-expect-error zudo-wind currently supports only configuration version 1.
  wind: { spec: 2 },
});

export const windRejectsTrueShorthand = defineConfig({
  // @ts-expect-error wind is either false or a configuration object.
  wind: true,
});

export const tailwindKeyIsRejected = defineConfig({
  // @ts-expect-error Tailwind configuration was removed in zfb 3.
  tailwind: { enabled: false },
});

export const windRejectsUnknownPlacement = defineConfig({
  // @ts-expect-error placement is after-authored or before-authored.
  wind: { utilities: { placement: "middle" } },
});
