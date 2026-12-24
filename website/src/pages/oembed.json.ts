import type { APIRoute } from "astro";
import { buildOEmbedPayload } from "../lib/seo";

export const GET: APIRoute = ({ site }) => {
  const payload = buildOEmbedPayload(site);
  return new Response(JSON.stringify(payload, null, 2), {
    headers: {
      "Content-Type": "application/json; charset=utf-8",
    },
  });
};
