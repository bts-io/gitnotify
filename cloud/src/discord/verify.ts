/**
 * Checks Discord's interaction signature: Ed25519 over `timestamp + raw body`, with the application's public key
 * (hex, from the Developer Portal). Requests older than five minutes are refused as replays.
 */
export async function verifyInteraction(
  publicKeyHex: string,
  signatureHex: string | null | undefined,
  timestamp: string | null | undefined,
  body: ArrayBuffer,
  now = Date.now(),
): Promise<boolean> {
  if (!signatureHex || !timestamp || !/^\d+$/.test(timestamp)) return false;
  if (Math.abs(now / 1000 - Number(timestamp)) > 300) return false;
  const key = hex(publicKeyHex);
  const signature = hex(signatureHex);
  if (key?.byteLength !== 32 || signature?.byteLength !== 64) return false;
  const publicKey = await crypto.subtle.importKey("raw", key, { name: "Ed25519" }, false, ["verify"]);
  const ts = new TextEncoder().encode(timestamp);
  const signed = new Uint8Array(ts.byteLength + body.byteLength);
  signed.set(ts, 0);
  signed.set(new Uint8Array(body), ts.byteLength);
  return crypto.subtle.verify("Ed25519", publicKey, signature, signed);
}

function hex(text: string): Uint8Array<ArrayBuffer> | undefined {
  if (text.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(text)) return undefined;
  const out = new Uint8Array(text.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = Number.parseInt(text.slice(i * 2, i * 2 + 2), 16);
  return out;
}
