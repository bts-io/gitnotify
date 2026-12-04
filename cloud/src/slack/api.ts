/**
 * The bot's Slack Web API calls (never reads messages). Waits out short 429s in place, like Discord's REST client;
 * anything longer throws RetryLater so a queue job is retried.
 */
export class RetryLater extends Error {
  constructor(readonly after: number) {
    super(`Slack asked to wait ${after}s`);
    this.name = "RetryLater";
  }
}

export type SlackResult = { ok: boolean; error?: string } & Record<string, unknown>;

/** Classify a conversations.info response for channel reuse. */
export function channelStatus(result: SlackResult): "private" | "public" | "unverified" {
  if (!result.ok) return "unverified";
  const channel = result.channel as { is_private?: boolean; is_archived?: boolean } | undefined;
  if (channel?.is_private === false) return "public";
  return channel?.is_private === true && !channel.is_archived ? "private" : "unverified";
}

export async function slackApi(
  token: string,
  method: string,
  args: Record<string, string | number | boolean>,
  { maxWait = 5 }: { maxWait?: number } = {},
): Promise<SlackResult> {
  const body = new URLSearchParams();
  for (const [key, value] of Object.entries(args)) if (key !== "token") body.set(key, String(value));
  for (let waits = 0; ; waits++) {
    let res: Response;
    try {
      res = await fetch(`https://slack.com/api/${method}`, {
        method: "POST",
        headers: { authorization: `Bearer ${token}`, "content-type": "application/x-www-form-urlencoded" },
        body,
      });
    } catch {
      throw new RetryLater(30);
    }
    if (res.status === 429) {
      const header = res.headers.get("retry-after");
      const parsed = header === null || header.trim() === "" ? NaN : Number(header);
      const after = Number.isFinite(parsed) && parsed >= 0 ? parsed : 5;
      if (after <= maxWait && waits < 3) {
        await new Promise((resolve) => setTimeout(resolve, after * 1000));
        continue;
      }
      throw new RetryLater(after);
    }
    if (res.status >= 500) throw new RetryLater(30);
    return await res.json<SlackResult>().catch(() => ({ ok: false, error: "bad_response" }));
  }
}

/** Only Slack's response hooks may receive private interaction replies. */
export function isSlackResponseUrl(url: string): boolean {
  return url.startsWith("https://hooks.slack.com/");
}
