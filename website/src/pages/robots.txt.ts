import type { APIRoute } from "astro";
import { resolveAbsoluteUrl } from "../lib/seo";

export const GET: APIRoute = ({ site }) => {
  const sitemapUrl = resolveAbsoluteUrl(site, "/sitemap.xml");
  const body = `User-agent: *\nAllow: /\n\nSitemap: ${sitemapUrl}\n`;
  return new Response(body, {
    headers: {
      "Content-Type": "text/plain; charset=utf-8",
    },
  });
};
