/**
 * Checks Slack's request signature: `X-Slack-Signature` is `v0=` plus the hex HMAC-SHA256 of
 * `v0:{X-Slack-Request-Timestamp}:{raw body}` keyed with the app's signing secret. Requests more than five minutes
 * away from now are refused as replays.
 */
export async function verifySlackRequest(
  signingSecret: string,
  signature: string | null | undefined,
  timestamp: string | null | undefined,
  body: ArrayBuffer,
  now = Date.now(),
): Promise<boolean> {
  if (!signingSecret || !signature || !timestamp || !/^\d+$/.test(timestamp)) return false;
  if (Math.abs(now / 1000 - Number(timestamp)) > 300) return false;
  const m = /^v0=([0-9a-fA-F]{64})$/.exec(signature);
  if (!m) return false;
  const expected = new Uint8Array(32);
  for (let i = 0; i < 32; i++) expected[i] = Number.parseInt(m[1]!.slice(i * 2, i * 2 + 2), 16);
  const key = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(signingSecret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["verify"],
  );
  const head = new TextEncoder().encode(`v0:${timestamp}:`);
  const signed = new Uint8Array(head.byteLength + body.byteLength);
  signed.set(head, 0);
  signed.set(new Uint8Array(body), head.byteLength);
  return crypto.subtle.verify("HMAC", key, expected, signed);
}
