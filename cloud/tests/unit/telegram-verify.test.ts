import { describe, expect, it } from "vitest";
import { verifyTelegramSecret } from "../../src/telegram/verify";

const SECRET = "test-telegram-webhook-secret";

describe("verifyTelegramSecret", () => {
  it("accepts the exact secret", async () => {
    expect(await verifyTelegramSecret(SECRET, SECRET)).toBe(true);
  });

  it("refuses a different secret, including one that differs only in its last character or length", async () => {
    expect(await verifyTelegramSecret(SECRET, "nope")).toBe(false);
    expect(await verifyTelegramSecret(SECRET, `${SECRET.slice(0, -1)}X`)).toBe(false);
    expect(await verifyTelegramSecret(SECRET, `${SECRET}x`)).toBe(false);
  });

  it("refuses a missing or empty header", async () => {
    expect(await verifyTelegramSecret(SECRET, undefined)).toBe(false);
    expect(await verifyTelegramSecret(SECRET, null)).toBe(false);
    expect(await verifyTelegramSecret(SECRET, "")).toBe(false);
  });

  it("refuses everything while no secret is configured", async () => {
    expect(await verifyTelegramSecret("", "")).toBe(false);
    expect(await verifyTelegramSecret(undefined, "anything")).toBe(false);
  });

  it("compares through the shared constant-time helper, never ===", async () => {
    const { readFileSync } = await import("node:fs");
    const src = readFileSync("src/telegram/verify.ts", "utf8");
    expect(src).toContain("sameSecret");
    expect(src).not.toMatch(/===\s*given|given\s*===/);
  });
});
