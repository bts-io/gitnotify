import type { DiscordMessage } from "./message";

const API = "https://discord.com/api/v10";
// Discord requires this shape for bot requests and may block others.
const USER_AGENT = "DiscordBot (https://api.gitnotify.app, 0.2.0)";

/** 50007: "Cannot send messages to this user" (no shared server, or DMs closed). Permanent for that person. */
export const CANNOT_DM = 50007;
/** 10008: "Unknown Message": the card was deleted in Discord; post a fresh one. */
export const UNKNOWN_MESSAGE = 10008;
/** 10015: "Unknown Webhook": the webhook was deleted or replaced. */
export const UNKNOWN_WEBHOOK = 10015;

export type SendResult =
  | { outcome: "sent"; status: number }
  /** Try again later: `after` is Discord's `retry_after` in seconds when it gave one (429). */
  | { outcome: "retry"; status: number; after?: number }
  /** Will never work as it is: a 4xx such as 50007, or a missing webhook. Logged, not retried. */
  | { outcome: "drop"; status: number; code?: number; reason: string };

/** Posts a new message through a channel webhook and returns its id, so the card can be edited later. */
export async function postWebhook(
  webhookUrl: string,
  body: DiscordMessage,
): Promise<{ result: SendResult; messageId?: string }> {
  const url = new URL(webhookUrl);
  // A webhook ignores components without this; application-owned webhooks may send interactive ones.
  url.searchParams.set("with_components", "true");
  url.searchParams.set("wait", "true");
  const res = await fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  if (!res.ok) return { result: await classify(res) };
  const sent = (await res.json().catch(() => null)) as { id?: unknown } | null;
  return {
    result: { outcome: "sent", status: res.status },
    ...(typeof sent?.id === "string" ? { messageId: sent.id } : {}),
  };
}

/** Edits a message the webhook posted earlier. An edit never notifies anyone. */
export async function editWebhookMessage(
  webhookUrl: string,
  messageId: string,
  body: DiscordMessage,
): Promise<SendResult> {
  const url = messageUrl(webhookUrl, messageId);
  url.searchParams.set("with_components", "true");
  const res = await fetch(url, {
    method: "PATCH",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ components: body.components, allowed_mentions: body.allowed_mentions }),
  });
  return classify(res);
}

export async function deleteWebhookMessage(webhookUrl: string, messageId: string): Promise<SendResult> {
  return classify(await fetch(messageUrl(webhookUrl, messageId), { method: "DELETE" }));
}

/** What a webhook URL points at (its token authorises the read). */
export async function describeWebhook(
  webhookUrl: string,
): Promise<
  { id: string; guildId: string; channelId: string; applicationId?: string; avatar?: string } | undefined
> {
  const res = await fetch(webhookUrl);
  if (!res.ok) return undefined;
  const w = (await res.json()) as {
    id?: string;
    guild_id?: string;
    channel_id?: string;
    application_id?: string | null;
    avatar?: string | null;
  };
  if (!w.id || !w.guild_id || !w.channel_id) return undefined;
  return {
    id: w.id,
    guildId: w.guild_id,
    channelId: w.channel_id,
    ...(w.application_id ? { applicationId: w.application_id } : {}),
    ...(w.avatar ? { avatar: w.avatar } : {}),
  };
}

/** Opens (or reuses) the DM channel with a user and sends, as the bot. */
export async function sendDm(
  botToken: string | undefined,
  userId: string,
  body: DiscordMessage,
): Promise<SendResult> {
  if (!botToken) return { outcome: "drop", status: 0, reason: "missing-secret" };
  const headers = {
    authorization: `Bot ${botToken}`,
    "content-type": "application/json",
    "user-agent": USER_AGENT,
  };
  const open = await fetch(`${API}/users/@me/channels`, {
    method: "POST",
    headers,
    body: JSON.stringify({ recipient_id: userId }),
  });
  if (!open.ok) return classify(open);
  const channel = (await open.json().catch(() => null)) as { id?: unknown } | null;
  if (typeof channel?.id !== "string") return { outcome: "retry", status: open.status };
  return classify(
    await fetch(`${API}/channels/${channel.id}/messages`, {
      method: "POST",
      headers,
      body: JSON.stringify(body),
    }),
  );
}

function messageUrl(webhookUrl: string, messageId: string): URL {
  const url = new URL(webhookUrl);
  url.pathname = `${url.pathname.replace(/\/$/, "")}/messages/${encodeURIComponent(messageId)}`;
  url.searchParams.delete("wait");
  return url;
}

/** Reads only Discord's status, error code and `retry_after`; the response body is never logged. */
export async function classify(res: Response): Promise<SendResult> {
  if (res.ok) {
    await res.body?.cancel();
    return { outcome: "sent", status: res.status };
  }
  const data = (await res.json().catch(() => null)) as { code?: unknown; retry_after?: unknown } | null;
  if (res.status === 429) {
    const after =
      typeof data?.retry_after === "number"
        ? data.retry_after
        : Number(res.headers.get("retry-after") ?? Number.NaN);
    return { outcome: "retry", status: 429, ...(Number.isFinite(after) ? { after } : {}) };
  }
  if (res.status >= 500) return { outcome: "retry", status: res.status };
  const code = typeof data?.code === "number" ? data.code : undefined;
  return {
    outcome: "drop",
    status: res.status,
    ...(code !== undefined ? { code } : {}),
    reason:
      code === CANNOT_DM
        ? "cannot-dm"
        : code === UNKNOWN_MESSAGE
          ? "unknown-message"
          : code === UNKNOWN_WEBHOOK
            ? "unknown-webhook"
            : "rejected",
  };
}
