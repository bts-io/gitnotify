import { readdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { siteUrl } from "../site-config.mjs";
import { pages } from "./docs-map.mjs";
import { htmlTags } from "./html-tags.mjs";

// Every internal link, asset and fragment in the built site must resolve to a built file.
const dist = fileURLToPath(new URL("../dist/", import.meta.url));
const files = new Set();

async function listFiles(prefix = "") {
  for (const entry of await readdir(join(dist, prefix), { withFileTypes: true })) {
    const name = prefix + entry.name;
    if (entry.isDirectory()) await listFiles(`${name}/`);
    else if (entry.isFile()) files.add(name);
  }
}

await listFiles();
for (const index of ["index.html", "404.html", "privacy/index.html", "terms/index.html", ...pages.map(({ slug }) => `${slug}/index.html`)]) {
  if (!files.has(index)) throw new Error(`Built page is missing: ${index}`);
}

const idsByFile = new Map();
const targetsByFile = new Map();
for (const file of files) {
  if (!file.endsWith(".html")) continue;
  const html = await readFile(join(dist, file), "utf8");
  const ids = new Set();
  const targets = new Set();
  for (const { name, attrs } of htmlTags(html)) {
    if (attrs.id) ids.add(attrs.id);
    if (["a", "area", "link", "image", "use"].includes(name)) targets.add(attrs.href ?? attrs["xlink:href"]);
    if (["script", "img", "source"].includes(name)) targets.add(attrs.src);
    if (["img", "source"].includes(name)) {
      for (const candidate of (attrs.srcset ?? "").split(",")) targets.add(candidate.trim().split(/\s+/)[0]);
    }
    if (name === "meta" && ["og:image", "twitter:image"].includes(attrs.property ?? attrs.name)) targets.add(attrs.content);
  }
  idsByFile.set(file, ids);
  targetsByFile.set(file, targets);
}

const errors = [];
for (const [file, targets] of targetsByFile) {
  for (const target of targets) {
    const ref = target?.trim();
    if (!ref || !(ref.startsWith("#") || /^\/(?!\/)/.test(ref) || ref.startsWith(`${siteUrl}/`))) continue;
    try {
      const url = new URL(ref, `${siteUrl}/${file}`);
      const name = decodeURIComponent(url.pathname).slice(1);
      const index = name ? `${name.replace(/\/$/, "")}/index.html` : "index.html";
      const resolved = files.has(name) ? name : index;
      if (url.origin !== siteUrl || !files.has(resolved)) {
        errors.push(`${file}: ${ref} has no built file`);
      } else if (url.hash && idsByFile.has(resolved) && !idsByFile.get(resolved).has(decodeURIComponent(url.hash.slice(1)))) {
        errors.push(`${file}: ${ref} has no target fragment in ${resolved}`);
      }
    } catch {
      errors.push(`${file}: invalid URL ${ref}`);
    }
  }
}

if (errors.length) {
  console.error(errors.join("\n"));
  process.exitCode = 1;
} else {
  console.log(`Verified internal links and assets in ${targetsByFile.size} HTML files.`);
}
