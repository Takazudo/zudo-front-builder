import { bindings, defineConfig } from "cf/config";
import * as entrypoint from "./dist/_worker.js" with { type: "cf-worker" };

export default defineConfig(({ mode }) => ({
  worker: {
    name: "zfb-docs",
    entrypoint,
    compatibilityDate: "2024-12-01",
    compatibilityFlags: ["nodejs_compat"],
    workersDev: true,
    previewUrls: true,
    env: { ASSETS: bindings.assets() },
    assets: { notFoundHandling: "404-page", runWorkerFirst: false },
    domains: mode === "production" ? ["zfb.zudolab.dev", "zfb.takazudomodular.com"] : [],
  },
}));
