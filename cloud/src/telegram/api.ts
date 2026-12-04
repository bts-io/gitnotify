export type TelegramResult<T = unknown> = {
  ok: boolean;
  result?: T;
  description?: string;
  /** Telegram's HTTP-like code on a refusal: 403 when a user never started the bot, 429 when too fast. */
  error_code?: number;
  parameters?: { retry_after?: number; migrate_to_chat_id?: number };
};

/** The bot's own user id: the number before the colon of its token. Undefined for any other shape. */
export function botUserId(token: string): number | undefined {
  const match = /^(\d+):/.exec(token);
  return match ? Number(match[1]) : undefined;
}

export class RetryLater extends Error {
  constructor(readonly after: number) {
    super(`Telegram asked to wait ${after}s`);
    this.name = "RetryLater";
  }
}

/** Fetch errors may contain the URL, which holds the bot token. Never expose the original error. */
export async function telegramApi<T = unknown>(
  token: string,
  method: string,
  params: Record<string, unknown> = {},
): Promise<TelegramResult<T>> {
  let response: Response;
  try {
    response = await fetch(`https://api.telegram.org/bot${token}/${method}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(params),
    });
  } catch {
    return { ok: false, description: "network error" };
  }
  try {
    // A response description must not echo the credential either.
    return JSON.parse(await response.text(), (_key, value: unknown) =>
      typeof value === "string" && token ? value.replaceAll(token, "<token>") : value,
    ) as TelegramResult<T>;
  } catch {
    return { ok: false, description: "bad response" };
  }
}
