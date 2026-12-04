import { renderEmail } from "../../relay/src/render";
import type { Digest } from "../core/digest";
import { open, seal } from "./crypto";
export type RelaySpace = {
  table: "discord_email_relays" | "slack_email_relays" | "telegram_email_relays";
  column: "guild_id" | "team_id" | "chat_id";
  id: string;
};
export type EmailResult =
  | { outcome: "sent"; status: number }
  | { outcome: "retry"; status: number; after?: number }
  | { outcome: "drop"; status: number; reason: string };

/**
 * A server's own email relay (#3): GitNotify signs a request saying whose digest it is; the relay, deployed in the
 * server's own Cloudflare account, looks up the address and sends from its own domain. Borderless never holds the
 * addresses or pays for the mail. Protocol v1 is in the relay repo's README.
 */

/** The relay lives in this repository, in `cloud/relay/`, with its own Deploy to Cloudflare button. */
export const RELAY_REPO = "https://github.com/bts-io/gitnotify/tree/main/cloud/relay";
/** After this many failed sends in a row, email is paused for the server until an admin tests the relay again. */
const PAUSE_AFTER = 3;

export type Relay = {
  url: string | null;
  secret: string;
  status: "pending" | "active" | "paused";
  failures: number;
};

export async function loadRelay(env: Env, space: RelaySpace): Promise<Relay | undefined> {
  const r = await env.DB.prepare(`SELECT * FROM ${space.table} WHERE ${space.column} = ?`)
    .bind(space.id)
    .first<{
      url: string | null;
      secret_ciphertext: string;
      secret_iv: string;
      key_version: number;
      status: Relay["status"];
      failures: number;
    }>();
  if (!r) return undefined;
  const secret = await open(env.GITNOTIFY_MASTER_KEY, {
    ciphertext: r.secret_ciphertext,
    iv: r.secret_iv,
    version: r.key_version,
  });
  return { url: r.url, secret, status: r.status, failures: r.failures };
}

/** A new shared secret for the server (shown to the admin once); any relay address is kept but must be retested. */
export function randomRelaySecret(): string {
  return btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(32))))
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
}

export async function newRelaySecret(
  env: Env,
  space: RelaySpace,
  now = Date.now(),
  secret = randomRelaySecret(),
): Promise<string> {
  const sealed = await seal(env.GITNOTIFY_MASTER_KEY, secret);
  await env.DB.prepare(
    `INSERT INTO ${space.table} (${space.column}, secret_ciphertext, secret_iv, key_version, status, failures, created_at, updated_at)
     VALUES (?, ?, ?, ?, 'pending', 0, ?, ?)
     ON CONFLICT (${space.column}) DO UPDATE SET secret_ciphertext = excluded.secret_ciphertext, secret_iv = excluded.secret_iv,
       key_version = excluded.key_version, status = 'pending', failures = 0, updated_at = excluded.updated_at`,
  )
    .bind(space.id, sealed.ciphertext, sealed.iv, sealed.version, now, now)
    .run();
  return secret;
}

/**
 * Why a relay address can't be used, or undefined. GitNotify POSTs private digests there, so only a public HTTPS
 * host by name: no IP literals, localhost, internal names, credentials or odd ports.
 */
export function relayUrlProblem(raw: string): string | undefined {
  let u: URL;
  try {
    u = new URL(raw);
  } catch {
    return "That isn't a URL.";
  }
  if (u.protocol !== "https:") return "The relay must use https://.";
  if (u.username || u.password) return "The URL can't carry a username or password.";
  if (u.port) return "Use the relay's normal HTTPS address, without a port.";
  const host = u.hostname.toLowerCase();
  if (/^[\d.]+$/.test(host) || host.includes(":") || host.startsWith("["))
    return "Use the relay's host name, not an IP address.";
  if (
    !host.includes(".") ||
    host === "localhost" ||
    /\.(localhost|local|internal|lan|home\.arpa|corp|intranet)$/.test(host)
  )
    return "That host isn't reachable on the public internet.";
  return undefined;
}

export type RelayPayload = {
  version: 1;
  platform?: "discord" | "slack" | "telegram";
  kind: "digest" | "test";
  reader: string;
  tz: string;
  slot: number;
  digest?: Digest;
};

/** POSTs a signed request to the relay's /digest. Redirects are refused: the address must be the relay itself. */
export async function postRelay(
  url: string,
  secret: string,
  id: string,
  payload: RelayPayload,
  timeoutMs = 8000,
): Promise<{ status: number; error?: string; reason?: string }> {
  const body = JSON.stringify(payload);
  const ts = String(Math.floor(Date.now() / 1000));
  const key = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const sig = new Uint8Array(
    await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(`${ts}.${id}.${body}`)),
  );
  const target = new URL(url);
  target.pathname = `${target.pathname.replace(/\/$/, "")}/digest`;
  try {
    const res = await fetch(target, {
      method: "POST",
      redirect: "manual",
      signal: AbortSignal.timeout(timeoutMs),
      headers: {
        "content-type": "application/json",
        "user-agent": "GitNotify (+https://api.gitnotify.app)",
        "x-gitnotify-timestamp": ts,
        "x-gitnotify-id": id,
        "x-gitnotify-signature": `v1=${[...sig].map((b) => b.toString(16).padStart(2, "0")).join("")}`,
      },
      body,
    });
    const data = (await res.json().catch(() => ({}))) as { error?: unknown; reason?: unknown };
    return {
      status: res.status,
      ...(typeof data.error === "string" ? { error: data.error.slice(0, 100) } : {}),
      ...(typeof data.reason === "string" ? { reason: data.reason.slice(0, 200) } : {}),
    };
  } catch (e) {
    return { status: 0, error: (e as Error).name === "TimeoutError" ? "timeout" : "unreachable" };
  }
}

/** What a relay answer means to the admin testing it. */
export function explainRelay(r: { status: number; error?: string; reason?: string }): string {
  if (r.status === 202) return "sent";
  if (r.status >= 300 && r.status < 400) return "the address redirects; use the relay's own address";
  if (r.status === 401)
    return "the relay refused the signature: set GITNOTIFY_SECRET on it to the secret from `/digest email`";
  if (r.status === 404 && r.error === "no recipient")
    return "your GitHub login isn't in the relay's RECIPIENTS, so it has nowhere to send the test";
  if (r.status === 404) return "nothing answered at /digest there: is it the relay's address?";
  if (r.status === 503) return "the relay isn't configured yet (GITNOTIFY_SECRET, RECIPIENTS and FROM)";
  if (r.status === 429) return "the relay's daily cap for you is reached; try tomorrow";
  if (r.status === 502) return `Cloudflare refused the email${r.reason ? `: ${r.reason}` : ""}`;
  if (r.status === 0)
    return r.error === "timeout" ? "the relay didn't answer in time" : "the relay couldn't be reached";
  return `the relay answered ${r.status}`;
}

/**
 * Built-in email: the operator's own send_email binding, for the operator's own servers (EMAIL_GUILDS). Self-hosters
 * and Borderless use this; teams on the hosted bot use their own relay instead.
 */
export function builtInEmail(env: Env, guildId: string): boolean {
  const guilds = (env.EMAIL_GUILDS ?? "").split(/[\s,]+/).filter(Boolean);
  return !!(env as { EMAIL?: unknown }).EMAIL && !!env.EMAIL_FROM && guilds.includes(guildId);
}

/** The reader's address from the operator's EMAIL_RECIPIENTS (GitHub logins are case-insensitive). */
export function builtInAddress(env: Env, login: string): string | undefined {
  let map: Record<string, unknown>;
  try {
    map = JSON.parse(env.EMAIL_RECIPIENTS ?? "{}") as Record<string, unknown>;
  } catch {
    return undefined;
  }
  const hit = Object.entries(map).find(([k]) => k.toLowerCase() === login.toLowerCase())?.[1];
  return typeof hit === "string" && /^[^\s@<>]+@[^\s@<>]+\.[^\s@<>]+$/.test(hit) ? hit : undefined;
}

/** Sends with the built-in binding, rendered with the relay's own Ember template, so there's one design. */
export async function sendBuiltIn(env: Env, payload: RelayPayload): Promise<EmailResult> {
  const to = builtInAddress(env, payload.reader);
  if (!to) return { outcome: "drop", status: 0, reason: "no-recipient" };
  const mail = renderEmail(payload);
  const email = (env as unknown as { EMAIL: { send(m: Record<string, string>): Promise<unknown> } }).EMAIL;
  try {
    await email.send({ from: env.EMAIL_FROM!, to, subject: mail.subject, html: mail.html, text: mail.text });
    return { outcome: "sent", status: 202 };
  } catch (e) {
    // The reason only: never the address or the content.
    console.warn({ msg: "email", outcome: "send-failed", error: String(e).slice(0, 200) });
    return { outcome: "retry", status: 502 };
  }
}

/** A scheduled email digest: built-in for the operator's servers, else the server's relay (paused after failures). */
export async function sendEmailDigest(
  env: Env,
  space: RelaySpace,
  id: string,
  payload: RelayPayload,
): Promise<EmailResult> {
  if (builtInEmail(env, space.id)) return sendBuiltIn(env, payload);
  const relay = await loadRelay(env, space);
  if (relay?.status !== "active" || !relay.url) return { outcome: "drop", status: 0, reason: "no-relay" };
  const r = await postRelay(relay.url, relay.secret, id, payload);
  // Sent, already sent (a replay after a lost answer), or a person-level refusal: the relay itself is fine.
  if ([202, 409, 404, 429].includes(r.status)) {
    await env.DB.prepare(`UPDATE ${space.table} SET failures = 0 WHERE ${space.column} = ?`)
      .bind(space.id)
      .run();
    return r.status === 202 || r.status === 409
      ? { outcome: "sent", status: r.status }
      : { outcome: "drop", status: r.status, reason: r.error ?? "refused" };
  }
  const failures = relay.failures + 1;
  const pause = failures >= PAUSE_AFTER || r.status === 401;
  await env.DB.prepare(
    `UPDATE ${space.table} SET failures = ?, status = ?, updated_at = ? WHERE ${space.column} = ?`,
  )
    .bind(failures, pause ? "paused" : "active", Date.now(), space.id)
    .run();
  if (pause) return { outcome: "drop", status: r.status, reason: "relay-paused" };
  return { outcome: "retry", status: r.status };
}

/** Store the outcome of the admin's signed relay test. */
export async function saveRelayTest(
  env: Env,
  space: RelaySpace,
  url: string,
  ok: boolean,
  now: number,
): Promise<void> {
  await env.DB.prepare(
    `UPDATE ${space.table} SET url = ?, status = ?, failures = 0, verified_at = ?, updated_at = ? WHERE ${space.column} = ?`,
  )
    .bind(url, ok ? "active" : "pending", ok ? now : null, now, space.id)
    .run();
}
