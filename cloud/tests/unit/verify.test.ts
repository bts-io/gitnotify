import { createHmac } from "node:crypto";
import { describe, expect, it } from "vitest";
import { verifySignature } from "../../src/core/github/verify";

const secret = "It's a Secret to Everybody";
const body = new TextEncoder().encode("Hello, World!").buffer as ArrayBuffer;
const sign = (s: string, b: ArrayBuffer) =>
  `sha256=${createHmac("sha256", s).update(Buffer.from(b)).digest("hex")}`;

describe("verifySignature", () => {
  it("accepts GitHub's documented example", async () => {
    // docs.github.com → Validating webhook deliveries → Testing the webhook payload validation.
    const header = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
    expect(await verifySignature(secret, body, header)).toBe(true);
    expect(sign(secret, body)).toBe(header);
  });

  it("refuses a missing, malformed or wrongly prefixed header", async () => {
    for (const header of [
      null,
      undefined,
      "",
      "sha256=",
      "sha256=zz",
      "sha1=abc",
      sign(secret, body).slice(7),
    ])
      expect(await verifySignature(secret, body, header)).toBe(false);
  });

  it("refuses the wrong secret", async () => {
    expect(await verifySignature(secret, body, sign("another secret", body))).toBe(false);
  });

  it("refuses a body with one flipped byte", async () => {
    const tampered = new Uint8Array(body.slice(0));
    tampered[0] = (tampered[0] ?? 0) ^ 1;
    expect(await verifySignature(secret, tampered.buffer, sign(secret, body))).toBe(false);
  });
});
