import type { APIRoute } from "astro";
import { resolveAbsoluteUrl } from "../lib/seo";

export const GET: APIRoute = ({ site }) => {
  const homeUrl = resolveAbsoluteUrl(site, "/");
  const lastMod = new Date().toISOString().split("T")[0] ?? "2026-12-24";
  const xml = `<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
  <url>
    <loc>${homeUrl}</loc>
    <lastmod>${lastMod}</lastmod>
    <changefreq>weekly</changefreq>
    <priority>1.0</priority>
  </url>
</urlset>
`;
  return new Response(xml, {
    headers: {
      "Content-Type": "application/xml; charset=utf-8",
    },
  });
};
