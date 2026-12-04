/**
 * AES-GCM encryption for per-server secrets (webhook URLs carry their token). The master key is a Worker secret:
 * `GITNOTIFY_MASTER_KEY = "v1:<base64 32 bytes>[,v2:<base64>…]"`. The highest version encrypts; any listed version
 * decrypts, so a key can be rotated by adding a new version and re-encrypting at leisure.
 */

export type Sealed = { ciphertext: string; iv: string; version: number };

type Keys = { latest: number; byVersion: Map<number, CryptoKey> };
const cache = new Map<string, Promise<Keys>>();

function keys(secret: string | undefined): Promise<Keys> {
  if (!secret) throw new Error("GITNOTIFY_MASTER_KEY is not set");
  let pending = cache.get(secret);
  if (!pending) {
    pending = (async () => {
      const byVersion = new Map<number, CryptoKey>();
      for (const part of secret.split(",")) {
        const m = /^v(\d+):([A-Za-z0-9+/=]+)$/.exec(part.trim());
        if (!m) throw new Error("GITNOTIFY_MASTER_KEY is malformed");
        const raw = Uint8Array.from(atob(m[2]!), (c) => c.charCodeAt(0));
        if (raw.byteLength !== 32) throw new Error("GITNOTIFY_MASTER_KEY keys must be 32 bytes");
        byVersion.set(
          Number(m[1]),
          await crypto.subtle.importKey("raw", raw, "AES-GCM", false, ["encrypt", "decrypt"]),
        );
      }
      return { latest: Math.max(...byVersion.keys()), byVersion };
    })();
    cache.set(secret, pending);
  }
  return pending;
}

export async function seal(secret: string | undefined, plaintext: string): Promise<Sealed> {
  const k = await keys(secret);
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = await crypto.subtle.encrypt(
    { name: "AES-GCM", iv },
    k.byVersion.get(k.latest)!,
    new TextEncoder().encode(plaintext),
  );
  return { ciphertext: b64(new Uint8Array(ct)), iv: b64(iv), version: k.latest };
}

export async function open(secret: string | undefined, sealed: Sealed): Promise<string> {
  const k = await keys(secret);
  const key = k.byVersion.get(sealed.version);
  if (!key) throw new Error(`no master key version ${sealed.version}`);
  const pt = await crypto.subtle.decrypt(
    { name: "AES-GCM", iv: unb64(sealed.iv) },
    key,
    unb64(sealed.ciphertext),
  );
  return new TextDecoder().decode(pt);
}

const b64 = (bytes: Uint8Array) => btoa(String.fromCharCode(...bytes));
const unb64 = (text: string) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
