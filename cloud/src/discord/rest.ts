/**
 * The bot's own REST calls for setup and repair (never reads messages). Waits out short 429s in place, since setup
 * runs in a queue job with minutes to spare; anything longer throws RetryLater so the job is retried by the queue.
 */

const API = "https://discord.com/api/v10";
const USER_AGENT = "DiscordBot (https://api.gitnotify.app, 0.3.0)";

export const VIEW_CHANNEL = 1n << 10n;
export const SEND_MESSAGES = 1n << 11n;
export const EMBED_LINKS = 1n << 14n;
export const READ_MESSAGE_HISTORY = 1n << 16n;
export const MANAGE_CHANNELS = 1n << 4n;
export const MANAGE_ROLES = 1n << 28n;
export const MANAGE_WEBHOOKS = 1n << 29n;
export const ADMINISTRATOR = 1n << 3n;

/** Everything /setup and repair need. 805391376. */
export const SETUP_PERMISSIONS =
  MANAGE_CHANNELS |
  MANAGE_ROLES |
  MANAGE_WEBHOOKS |
  VIEW_CHANNEL |
  SEND_MESSAGES |
  EMBED_LINKS |
  READ_MESSAGE_HISTORY;

export class RetryLater extends Error {
  constructor(readonly after: number) {
    super(`Discord asked to wait ${after}s`);
    this.name = "RetryLater";
  }
}

export type Rest = { ok: boolean; status: number; data: Record<string, unknown> | undefined };

export async function bot(
  env: Env,
  method: string,
  path: string,
  body?: unknown,
  attempt = 0,
): Promise<Rest> {
  const res = await fetch(`${API}${path}`, {
    method,
    headers: {
      authorization: `Bot ${env.DISCORD_BOT_TOKEN}`,
      "content-type": "application/json",
      "user-agent": USER_AGENT,
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  const data = (await res.json().catch(() => undefined)) as Record<string, unknown> | undefined;
  if (res.status === 429) {
    const after = typeof data?.retry_after === "number" ? data.retry_after : 5;
    if (after <= 5 && attempt < 3) {
      await new Promise((r) => setTimeout(r, Math.ceil(after * 1000)));
      return bot(env, method, path, body, attempt + 1);
    }
    throw new RetryLater(after);
  }
  if (res.status >= 500) throw new RetryLater(30);
  return { ok: res.ok, status: res.status, data };
}

let avatar: Promise<string | undefined> | undefined;

/**
 * The bot's picture (else the app icon) as a data URI, for the webhooks it creates: a webhook made without one shows
 * Discord's default avatar on every card. Looked up once per isolate.
 */
export function botAvatar(env: Env): Promise<string | undefined> {
  avatar ??= (async () => {
    const me = await bot(env, "GET", "/users/@me");
    const app = me.data?.avatar ? undefined : await bot(env, "GET", "/applications/@me");
    const url = me.data?.avatar
      ? `https://cdn.discordapp.com/avatars/${me.data.id}/${me.data.avatar}.png?size=256`
      : app?.data?.icon
        ? `https://cdn.discordapp.com/app-icons/${app.data.id}/${app.data.icon}.png?size=256`
        : undefined;
    if (!url) return undefined;
    const res = await fetch(url);
    if (!res.ok) return undefined;
    const bytes = new Uint8Array(await res.arrayBuffer());
    let binary = "";
    for (const b of bytes) binary += String.fromCharCode(b);
    return `data:image/png;base64,${btoa(binary)}`;
  })().catch(() => {
    avatar = undefined;
    return undefined;
  });
  return avatar;
}

let spinner: string | undefined;

/**
 * An animated spinner for "working…" messages. Discord only animates a deferred slash command's "thinking…", not a
 * button click, so the app keeps its own emoji: found by name, uploaded the first time. ⏳ if that fails.
 */
export async function loading(env: Env): Promise<string> {
  if (spinner) return spinner;
  try {
    const path = `/applications/${env.DISCORD_APPLICATION_ID}/emojis`;
    const list = await bot(env, "GET", path);
    const items = (list.data?.items ?? []) as { id: string; name: string }[];
    let found = items.find((e) => e.name === "gitnotify_loading");
    if (!found && list.ok) {
      const { SPINNER_GIF } = await import("./spinner");
      const made = await bot(env, "POST", path, { name: "gitnotify_loading", image: SPINNER_GIF });
      if (made.ok && typeof made.data?.id === "string")
        found = { id: made.data.id, name: "gitnotify_loading" };
    }
    if (found) spinner = `<a:gitnotify_loading:${found.id}>`;
  } catch {
    // Discord busy: the hourglass will do this time.
  }
  return spinner ?? "⏳";
}

/** Tests only: forget the cached picture. */
export const resetAvatar = () => {
  avatar = undefined;
  spinner = undefined;
};

const IS_COMPONENTS_V2 = 1 << 15;

/**
 * Edits the private message an interaction started (deferred replies). The token is good for 15 minutes. The
 * Components V2 flag must be set on the edit: a deferred reply starts as a plain "thinking…" message, and Discord
 * rejects a container without it (the reply then keeps "thinking" forever).
 */
export async function editOriginal(env: Env, token: string, body: Record<string, unknown>): Promise<number> {
  const res = await fetch(`${API}/webhooks/${env.DISCORD_APPLICATION_ID}/${token}/messages/@original`, {
    method: "PATCH",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ ...body, flags: IS_COMPONENTS_V2 }),
  });
  const detail = res.ok ? undefined : ((await res.json().catch(() => ({}))) as { code?: number }).code;
  if (res.ok) await res.body?.cancel();
  if (!res.ok)
    console.warn({ msg: "interaction-edit", outcome: "rejected", status: res.status, code: detail });
  return res.status;
}

export function has(bits: string | undefined, need: bigint): boolean {
  try {
    const v = BigInt(bits ?? "0");
    return (v & ADMINISTRATOR) === ADMINISTRATOR || (v & need) === need;
  } catch {
    return false;
  }
}

export function missing(bits: string | undefined, need: bigint): string[] {
  const names: [string, bigint][] = [
    ["Manage Channels", MANAGE_CHANNELS],
    ["Manage Roles", MANAGE_ROLES],
    ["Manage Webhooks", MANAGE_WEBHOOKS],
    ["View Channel", VIEW_CHANNEL],
    ["Send Messages", SEND_MESSAGES],
    ["Embed Links", EMBED_LINKS],
    ["Read Message History", READ_MESSAGE_HISTORY],
  ];
  return names.filter(([, bit]) => (need & bit) === bit && !has(bits, bit)).map(([n]) => n);
}
