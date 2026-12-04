import type { Context } from "hono";

/** The small HTML page wrapper the connect and install web flows share. */
export function page(
  // biome-ignore lint/suspicious/noExplicitAny: any route's context
  c: Context<{ Bindings: Env }, any>,
  title: string,
  body: string,
  status: 200 | 400 | 410 | 502 | 503 = 200,
) {
  return c.html(
    `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>${esc(title)} · GitNotify</title><meta name="referrer" content="no-referrer">
<style>
:root{color-scheme:light dark;--bg:#fafaf9;--fg:#1c1917;--muted:#78716c;--card:#fff;--line:#e7e5e4;--accent:#f59e0b}
@media (prefers-color-scheme:dark){:root{--bg:#0c0a09;--fg:#f5f5f4;--muted:#a8a29e;--card:#1c1917;--line:#292524}}
body{margin:0;background:var(--bg);color:var(--fg);font:16px/1.5 system-ui,sans-serif}
main{max-width:34rem;margin:0 auto;padding:3rem 1rem}
h1{font-size:1.4rem;margin:0 0 1rem}h1::before{content:"";display:inline-block;width:.6rem;height:.6rem;border-radius:50%;background:var(--accent);margin-right:.5rem;vertical-align:middle}
.repo{display:flex;gap:.6rem;align-items:center;padding:.7rem .9rem;border:1px solid var(--line);border-radius:.6rem;background:var(--card);margin:.5rem 0}
.repo small{margin-left:auto;color:var(--muted)}
button{margin-top:1rem;padding:.65rem 1.1rem;border:0;border-radius:.5rem;background:var(--fg);color:var(--bg);font:inherit;cursor:pointer}
.bar{position:sticky;top:0;z-index:1;display:flex;gap:.75rem;align-items:center;padding:.6rem 0;background:var(--bg)}
.bar input{flex:1;min-width:0;padding:.65rem .9rem;border:1px solid var(--line);border-radius:.6rem;background:var(--card);color:var(--fg);font:inherit}
.bar input:focus{outline:2px solid var(--accent);outline-offset:1px}.bar span{white-space:nowrap}
.repo[hidden],.bar[hidden]{display:none}.repo span{overflow-wrap:anywhere}
.submit{position:sticky;bottom:0;padding:.5rem 0 1rem;background:linear-gradient(transparent,var(--bg) 40%)}
.muted{color:var(--muted);font-size:.9rem}a{color:inherit}code{font-size:.9em}
</style></head><body><main><h1>${esc(title)}</h1>${body}</main></body></html>`,
    status,
  );
}

export function esc(s: string) {
  return s.replace(
    /[&<>"']/g,
    (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[ch]!,
  );
}
