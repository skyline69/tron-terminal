import { defineConfig } from "astro/config";

const siteUrl = process.env["SITE_URL"] ?? "https://tron.dasguney.com";

export default defineConfig({
  site: siteUrl,
  output: "static",
  build: {
    inlineStylesheets: "auto",
  },
});
