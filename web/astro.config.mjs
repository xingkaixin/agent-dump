// @ts-check
import { readdirSync, readFileSync } from "node:fs";
import { appendFile, readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { join } from "node:path";
import { defineConfig } from "astro/config";
import sitemap from "@astrojs/sitemap";

const cargoSource = readFileSync(
  new URL("../Cargo.toml", import.meta.url),
  "utf8",
);
const versionMatch = cargoSource.match(/^version\s*=\s*"([^"]+)"/m);
if (!versionMatch) {
  throw new Error("Could not read package version from Cargo.toml");
}
const version = versionMatch[1];

const i18nSource = readFileSync(
  new URL("./src/lib/i18n.ts", import.meta.url),
  "utf8",
);
const latestReleaseDate =
  i18nSource.match(/date:\s*"(\d{4}-\d{2}-\d{2})"/)?.[1] ?? "";

function collectSitemapLastmod() {
  const map = new Map();
  const pagesDir = fileURLToPath(new URL("./src/pages", import.meta.url));
  const localeLatest = new Map();

  for (const [locale, relDir, urlPrefix] of [
    ["en", "guides", "/guides/"],
    ["zh", join("zh", "guides"), "/zh/guides/"],
    ["ja", join("ja", "guides"), "/ja/guides/"],
  ]) {
    const dir = join(pagesDir, relDir);
    let latestGuide = "";
    for (const name of readdirSync(dir)) {
      if (!name.endsWith(".md")) continue;
      const raw = readFileSync(join(dir, name), "utf8");
      const updated = raw.match(/^updated:\s*"?(\d{4}-\d{2}-\d{2})"?/m)?.[1];
      const slug = raw.match(/^slug:\s*"?([^"\r\n]+)"?/m)?.[1];
      if (!updated || !slug) continue;
      map.set(`${urlPrefix}${slug}/`, updated);
      if (updated > latestGuide) latestGuide = updated;
    }
    if (latestGuide) {
      map.set(urlPrefix, latestGuide);
      localeLatest.set(locale, latestGuide);
    }
  }

  for (const [locale, homePath] of [
    ["en", "/"],
    ["zh", "/zh/"],
    ["ja", "/ja/"],
  ]) {
    const guideDate = localeLatest.get(locale) ?? "";
    const homeDate =
      guideDate > latestReleaseDate ? guideDate : latestReleaseDate;
    if (homeDate) map.set(homePath, homeDate);
  }
  return map;
}

const sitemapLastmod = collectSitemapLastmod();

// https://astro.build/config
export default defineConfig({
  site: "https://agent-dump.xingkaixin.me",
  markdown: {
    shikiConfig: {
      themes: { light: "github-light", dark: "github-dark" },
      defaultColor: false,
    },
  },
  // `en` serves from `/`; translated locales use stable, prefixed paths.
  i18n: {
    defaultLocale: "en",
    locales: ["en", "zh", "ja"],
    routing: { prefixDefaultLocale: false },
  },
  integrations: [
    sitemap({
      i18n: {
        defaultLocale: "en",
        locales: { en: "en", zh: "zh-Hans", ja: "ja" },
      },
      serialize(item) {
        const pathname = new URL(item.url).pathname;
        const lastmod = sitemapLastmod.get(pathname);
        if (lastmod) {
          item.lastmod = lastmod;
        }
        if (item.links && !item.links.some((link) => link.lang === "x-default")) {
          const enLink = item.links.find((link) => link.lang === "en");
          if (enLink) {
            item.links.push({ lang: "x-default", url: enLink.url });
          }
        }
        return item;
      },
    }),
    {
      name: "static-asset-hints",
      hooks: {
        "astro:build:done": async ({ dir, assets }) => {
          const headers = [];
          for (const file of [...assets.values()].flat()) {
            if (!file.pathname.endsWith(".html")) continue;
            if (file.pathname.endsWith("/404.html")) continue;
            const html = await readFile(file, "utf8");
            const hints = [];
            for (const [link] of html.matchAll(/<link\b[^>]*>/g)) {
              const href = link.match(/\bhref="([^"]+)"/)?.[1];
              if (!href) continue;
              if (/\brel="stylesheet"/.test(link)) {
                if (/MobileDock/i.test(href)) continue;
                hints.push(`<${href}>; rel=preload; as=style`);
              } else if (/\brel="preload"/.test(link) && /\bas="font"/.test(link)) {
                hints.push(`<${href}>; rel=preload; as=font; type="font/woff2"; crossorigin`);
              }
            }
            if (!hints.length) continue;
            const path = file.pathname.slice(dir.pathname.length).replace(/index\.html$/, "");
            headers.push(`/${path}\n  Link: ${hints.join(", ")}\n`);
          }
          await appendFile(new URL("_headers", dir), `\n${headers.join("\n")}`);
        },
      },
    },
  ],
  vite: {
    define: {
      __AGENT_DUMP_VERSION__: JSON.stringify(version),
    },
  },
});
