import sitemap from "@astrojs/sitemap";
import starlight from "@astrojs/starlight";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "astro/config";
import { rehypeFocusableTables, remarkGuideLinks, sections } from "./scripts/docs-map.mjs";
import { description, ogImage, ogImageAlt, repo, siteUrl, title } from "./site-config.mjs";

export default defineConfig({
  site: siteUrl,
  output: "static",
  // The brand files live once, at the repository root, under their approved names.
  publicDir: "../assets",
  trailingSlash: "always",
  // Load a page as soon as its link is hovered or focused, so moving between pages feels instant.
  prefetch: { prefetchAll: true, defaultStrategy: "hover" },
  build: { inlineStylesheets: "never" },
  markdown: {
    smartypants: false,
    remarkPlugins: [remarkGuideLinks],
    rehypePlugins: [rehypeFocusableTables],
  },
  vite: { plugins: [tailwindcss()] },
  integrations: [
    sitemap({ filter: (url) => new URL(url).pathname !== "/404/" }),
    starlight({
      title,
      description,
      components: { SiteTitle: "./src/components/DocsSiteTitle.astro" },
      disable404Route: true,
      social: [{ icon: "github", label: "GitNotify on GitHub", href: repo }],
      favicon: "/favicon.ico",
      sidebar: sections.map(({ label, pages }) => ({
        label,
        collapsed: label !== "Start here",
        items: pages.map(({ label, slug }) => ({ label, slug })),
      })),
      head: [
        { tag: "link", attrs: { rel: "apple-touch-icon", href: "/icon-180.png" } },
        { tag: "meta", attrs: { property: "og:image", content: ogImage } },
        { tag: "meta", attrs: { property: "og:image:alt", content: ogImageAlt } },
        { tag: "meta", attrs: { name: "twitter:card", content: "summary_large_image" } },
        { tag: "meta", attrs: { name: "twitter:image", content: ogImage } },
        { tag: "meta", attrs: { name: "twitter:image:alt", content: ogImageAlt } },
      ],
      customCss: ["./src/styles/global.css", "./src/styles/starlight.css"],
    }),
  ],
});
