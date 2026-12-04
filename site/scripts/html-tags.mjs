// Astro emits well-formed tags. Skip comments and raw script/style text so
// strings inside them are not mistaken for document references.
export function* htmlTags(html) {
  const clean = html.replace(/<!--[\s\S]*?-->/g, "").replace(
    /(<(script|style)\b(?:[^>"']|"[^"]*"|'[^']*')*>)[\s\S]*?<\/\2\s*>/gi,
    "$1",
  );
  for (const [, name, raw = ""] of clean.matchAll(/<([a-z][\w:-]*)(\s+(?:[^>"']|"[^"]*"|'[^']*')*)?\/?>/gi)) {
    const attrs = Object.create(null);
    for (const [, key, double, single, plain] of raw.matchAll(/([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g)) {
      attrs[key.toLowerCase()] ??= (double ?? single ?? plain ?? "").replace(/&amp;/g, "&");
    }
    yield { name: name.toLowerCase(), attrs };
  }
}
