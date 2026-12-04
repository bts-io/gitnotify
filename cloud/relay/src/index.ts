import { renderEmail } from "./render";
import type { Payload } from "./types";

/**
 * GitNotify's email relay. It runs in the team's own Cloudflare account and sends from their own domain, so their
 * digests never pass through anyone else's mail. It is not an open relay: GitNotify only says *whose* digest this
 * is; the address comes from this relay's own RECIPIENTS, and the send_email binding can pin those addresses too.
 *
 *   POST /digest   X-GitNotify-Timestamp, X-GitNotify-Id, X-GitNotify-Signature: v1=<hex HMAC-SHA256>
 *                  over `${timestamp}.${id}.${body}` with GITNOTIFY_SECRET.
 */

type Env = {
  EMAIL: {
    send(message: {
      from: string;
      to: string;
      subject: string;
      html: string;
      text: string;
    }): Promise<unknown>;
  };
  SEEN: KVNamespace;
  GITNOTIFY_SECRET: string;
  RECIPIENTS: string;
  FROM: string;
  DAILY_CAP?: string;
};

const MAX_BODY = 256 * 1024;
const WINDOW = 5 * 60;

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    if (request.method === "GET" && url.pathname === "/")
      return json(200, { service: "gitnotify-email-relay" });
    if (request.method !== "POST" || url.pathname !== "/digest") return json(404, { error: "not found" });
    if (!env.GITNOTIFY_SECRET || !env.FROM || !env.RECIPIENTS)
      return json(503, { error: "relay not configured" });

    const body = await request.text();
    if (body.length > MAX_BODY) return json(413, { error: "too large" });
    const ts = request.headers.get("x-gitnotify-timestamp") ?? "";
    const id = request.headers.get("x-gitnotify-id") ?? "";
    const signature = request.headers.get("x-gitnotify-signature") ?? "";
    if (!/^\d{9,11}$/.test(ts) || !/^[\w:.-]{1,200}$/.test(id)) return json(400, { error: "bad headers" });
    if (Math.abs(Date.now() / 1000 - Number(ts)) > WINDOW) return json(401, { error: "stale" });
    if (!(await verify(env.GITNOTIFY_SECRET, `${ts}.${id}.${body}`, signature)))
      return json(401, { error: "bad signature" });
    // Nothing is read from the body, or remembered, before the signature checks out.
    if (await env.SEEN.get(`id:${id}`)) return json(409, { error: "duplicate" });

    let payload: Payload;
    try {
      payload = JSON.parse(body) as Payload;
    } catch {
      return json(400, { error: "invalid JSON" });
    }
    if (payload.version !== 1 || typeof payload.reader !== "string")
      return json(400, { error: "unsupported" });

    const to = recipient(env.RECIPIENTS, payload.reader);
    if (!to) return json(404, { error: "no recipient" });

    const day = new Date().toISOString().slice(0, 10);
    const capKey = `cap:${payload.reader.toLowerCase()}:${day}`;
    const sent = Number((await env.SEEN.get(capKey)) ?? "0");
    if (sent >= Number(env.DAILY_CAP ?? "6")) return json(429, { error: "daily cap reached" });

    const mail = renderEmail(payload);
    try {
      await env.EMAIL.send({ from: env.FROM, to, subject: mail.subject, html: mail.html, text: mail.text });
    } catch (e) {
      // Only the reason, never the address or the content.
      console.warn({ msg: "relay", id, outcome: "send-failed", error: String(e).slice(0, 200) });
      return json(502, { error: "send failed", reason: String((e as Error).message ?? e).slice(0, 200) });
    }
    await Promise.all([
      env.SEEN.put(`id:${id}`, "1", { expirationTtl: 24 * 60 * 60 }),
      env.SEEN.put(capKey, String(sent + 1), { expirationTtl: 2 * 24 * 60 * 60 }),
    ]);
    console.log({ msg: "relay", id, kind: payload.kind, outcome: "sent" });
    return json(202, { sent: true });
  },
} satisfies ExportedHandler<Env>;

/** The reader's address from the relay's own config (logins are case-insensitive on GitHub). */
function recipient(config: string, login: string): string | undefined {
  let map: Record<string, unknown>;
  try {
    map = JSON.parse(config) as Record<string, unknown>;
  } catch {
    return undefined;
  }
  const hit = Object.entries(map).find(([k]) => k.toLowerCase() === login.toLowerCase())?.[1];
  return typeof hit === "string" && /^[^\s@<>]+@[^\s@<>]+\.[^\s@<>]+$/.test(hit) ? hit : undefined;
}

async function verify(secret: string, data: string, header: string): Promise<boolean> {
  const hex = /^v1=([0-9a-f]{64})$/.exec(header)?.[1];
  if (!hex) return false;
  const key = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["verify"],
  );
  const bytes = new Uint8Array(hex.match(/../g)!.map((b) => Number.parseInt(b, 16)));
  // crypto.subtle.verify compares in constant time.
  return crypto.subtle.verify("HMAC", key, bytes, new TextEncoder().encode(data));
}

const json = (status: number, data: unknown) =>
  new Response(JSON.stringify(data), { status, headers: { "content-type": "application/json" } });
