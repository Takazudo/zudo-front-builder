import { defineConfig } from "cf/config";

export default defineConfig(({ mode }) => ({
  worker: {
    name: "zfb-showcase",
    compatibilityDate: "2024-12-01",
    workersDev: true,
    previewUrls: true,
    assets: { notFoundHandling: "404-page" },
    domains: mode === "production" ? ["create-zfb.takazudomodular.com"] : [],
  },
}));
