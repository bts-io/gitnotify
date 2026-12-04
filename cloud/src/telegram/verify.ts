import { sameSecret } from "../shared/secret";

/**
 * Checks `X-Telegram-Bot-Api-Secret-Token` against the secret given to setWebhook, in constant time. False when
 * either side is missing or empty.
 */
export async function verifyTelegramSecret(
  expected: string | null | undefined,
  given: string | null | undefined,
): Promise<boolean> {
  if (!expected || !given) return false;
  return sameSecret(expected, given);
}
