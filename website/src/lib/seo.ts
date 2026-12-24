import { SITE } from "../data/content";

const DISCORD_COMPONENT_EMBED_MAX_BYTES = 3000;

interface DiscordTextDisplay {
  readonly type: 10;
  readonly content: string;
}

interface DiscordThumbnail {
  readonly type: 11;
  readonly media: { readonly url: string };
  readonly description?: string;
}

interface DiscordLinkButton {
  readonly type: 2;
  readonly style: 5;
  readonly url: string;
  readonly label: string;
}

interface DiscordSection {
  readonly type: 9;
  readonly components: readonly DiscordTextDisplay[];
  readonly accessory: DiscordThumbnail | DiscordLinkButton;
}

interface DiscordMediaGalleryItem {
  readonly media: { readonly url: string };
  readonly description?: string;
}

interface DiscordMediaGallery {
  readonly type: 12;
  readonly items: readonly DiscordMediaGalleryItem[];
}

interface DiscordSeparator {
  readonly type: 14;
  readonly spacing?: 1 | 2;
}

interface DiscordActionRow {
  readonly type: 1;
  readonly components: readonly DiscordLinkButton[];
}

type DiscordContainerChild =
  | DiscordSection
  | DiscordMediaGallery
  | DiscordSeparator
  | DiscordTextDisplay
  | DiscordActionRow;

export interface DiscordComponentEmbedPayload {
  readonly component: {
    readonly type: 17;
    readonly spoiler: false;
    readonly accent_color: number;
    readonly components: readonly DiscordContainerChild[];
  };
}

export interface OEmbedPayload {
  readonly version: "1.0";
  readonly type: "link";
  readonly title: string;
  readonly author_name: string;
  readonly author_url: string;
  readonly provider_name: string;
  readonly provider_url: string;
  readonly thumbnail_url: string;
  readonly thumbnail_width: number;
  readonly thumbnail_height: number;
}

export function resolveSiteOrigin(site: URL | undefined): string {
  const origin = site ? site.origin : "https://tron.dasguney.com";
  return origin.endsWith("/") ? origin.slice(0, -1) : origin;
}

export function resolveAbsoluteUrl(site: URL | undefined, path: string): string {
  const base = resolveSiteOrigin(site);
  const normalizedPath = path.startsWith("/") ? path : `/${path}`;
  return `${base}${normalizedPath}`;
}

function safeInlineJson(value: unknown): string {
  return JSON.stringify(value).replace(/</g, "\\u003c");
}

/**
 * Builds a Discord Component Embed payload following
 * https://docs.discord.com/developers/link-previews/component-embeds
 * and verifies Discord's strict 3,000-byte limit at build time.
 */
export function buildDiscordComponentEmbedJson(site: URL | undefined): string {
  const homeUrl = resolveAbsoluteUrl(site, "/");
  const iconUrl = resolveAbsoluteUrl(site, "/tron-icon.png");
  const ogCardUrl = resolveAbsoluteUrl(site, SITE.ogImagePath);
  const splashUrl = resolveAbsoluteUrl(site, "/tron-splash.png");
  const installUrl = `${homeUrl}#install`;

  const payload: DiscordComponentEmbedPayload = {
    component: {
      type: 17,
      spoiler: false,
      accent_color: SITE.accentColorInt,
      components: [
        {
          type: 9,
          components: [
            {
              type: 10,
              content: `# **[${SITE.name}](${homeUrl})**\nGPU-accelerated terminal emulator in Rust for Linux and macOS. Opens in 57 ms with wgpu rendering, harfrust shaping, and 42 built-in WGSL shaders.`,
            },
          ],
          accessory: {
            type: 11,
            media: { url: iconUrl },
            description: "tron icon",
          },
        },
        {
          type: 12,
          items: [
            {
              media: { url: ogCardUrl },
              description: "tron GPU terminal emulator preview",
            },
            {
              media: { url: splashUrl },
              description: "tron startup screen with horizon grid shader",
            },
          ],
        },
        {
          type: 14,
          spacing: 1,
        },
        {
          type: 10,
          content:
            "**Medians at 100x30 (9 runs)**\nLaunch **57 ms** · Unicode 31 MiB **334 ms** · True color 44 MiB **572 ms** · ASCII 54 MiB **692 ms**",
        },
        {
          type: 1,
          components: [
            { type: 2, style: 5, url: installUrl, label: "Install" },
            { type: 2, style: 5, url: SITE.repoUrl, label: "GitHub" },
            { type: 2, style: 5, url: SITE.releasesUrl, label: "Releases" },
            { type: 2, style: 5, url: SITE.wikiUrl, label: "Docs" },
          ],
        },
      ],
    },
  };

  const serialized = safeInlineJson(payload);
  const byteLength = new TextEncoder().encode(serialized).length;
  if (byteLength > DISCORD_COMPONENT_EMBED_MAX_BYTES) {
    throw new Error(
      `Discord component embed exceeds ${DISCORD_COMPONENT_EMBED_MAX_BYTES} bytes (${byteLength} bytes).`,
    );
  }
  return serialized;
}

export function buildOEmbedPayload(site: URL | undefined): OEmbedPayload {
  return {
    version: "1.0",
    type: "link",
    title: SITE.title,
    author_name: SITE.author,
    author_url: SITE.authorUrl,
    provider_name: SITE.name,
    provider_url: resolveSiteOrigin(site),
    thumbnail_url: resolveAbsoluteUrl(site, SITE.ogImagePath),
    thumbnail_width: SITE.ogImageWidth,
    thumbnail_height: SITE.ogImageHeight,
  };
}

export function buildStructuredDataJson(site: URL | undefined): string {
  const homeUrl = resolveAbsoluteUrl(site, "/");
  const ogCardUrl = resolveAbsoluteUrl(site, SITE.ogImagePath);
  const splashUrl = resolveAbsoluteUrl(site, "/tron-splash.png");

  const graph = {
    "@context": "https://schema.org",
    "@graph": [
      {
        "@type": "WebSite",
        "@id": `${homeUrl}#website`,
        url: homeUrl,
        name: SITE.name,
        description: SITE.description,
        inLanguage: "en",
      },
      {
        "@type": "SoftwareApplication",
        "@id": `${homeUrl}#software`,
        name: SITE.name,
        url: homeUrl,
        description: SITE.description,
        applicationCategory: "DeveloperApplication",
        applicationSubCategory: "Terminal Emulator",
        operatingSystem: "Linux, macOS",
        softwareVersion: SITE.version,
        isAccessibleForFree: true,
        license: "https://opensource.org/licenses/MIT",
        downloadUrl: SITE.releasesUrl,
        codeRepository: SITE.repoUrl,
        image: ogCardUrl,
        screenshot: splashUrl,
        author: {
          "@type": "Person",
          name: SITE.author,
          url: SITE.authorUrl,
        },
        offers: {
          "@type": "Offer",
          price: "0",
          priceCurrency: "USD",
        },
        featureList: [
          "wgpu GPU-accelerated rendering on Linux (Wayland/X11) and macOS (Metal)",
          "57 ms cold startup and 500 MiB/s headless parser throughput",
          "HarfBuzz-grade text shaping via harfrust with ligatures and bidi support",
          "42 built-in WGSL post-processing shaders and 460+ color themes",
          "Kitty graphics protocol, iTerm2 inline images, and Sixel",
          "Live 5-tab inspector, AccessKit screen reader support, TLA+ and Lean 4 formal proofs",
        ],
      },
    ],
  };

  return safeInlineJson(graph);
}
