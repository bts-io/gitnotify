import { createHmac } from "node:crypto";
import { describe, expect, it } from "vitest";
import { verifySlackRequest } from "../../src/slack/verify";

// docs.slack.dev → Verifying requests from Slack → the worked example (secret, timestamp, body, signature).
const DOC_SECRET = "8f742231b10e8888abcd99yyyzzz85a5";
const DOC_TS = "1531420618";
const DOC_BODY =
  "token=xyzz0WbapA4vBCDEFasx0q6G&team_id=T1DC2JH3J&team_domain=testteamnow&channel_id=G8PSS9T3V&channel_name=foobar&user_id=U2CERLKJA&user_name=roadrunner&command=%2Fwebhook-collect&text=&response_url=https%3A%2F%2Fhooks.slack.com%2Fcommands%2FT1DC2JH3J%2F397700885554%2F96rGlfmibIGlgcZRskXaIFfN&trigger_id=398738663015.47445629121.803a0bc887a14d10d2c447fce8b6703c";
const DOC_SIG = "v0=a2114d57b48eac39b9ad189dd8316235a7b4a8d21a10bd27519666489c69b503";
const DOC_NOW = Number(DOC_TS) * 1000;

const bytes = (s: string) => new TextEncoder().encode(s).buffer as ArrayBuffer;
const sign = (secret: string, ts: string, body: string) =>
  `v0=${createHmac("sha256", secret).update(`v0:${ts}:${body}`).digest("hex")}`;

describe("verifySlackRequest", () => {
  it("accepts Slack's documented example", async () => {
    expect(sign(DOC_SECRET, DOC_TS, DOC_BODY)).toBe(DOC_SIG);
    expect(await verifySlackRequest(DOC_SECRET, DOC_SIG, DOC_TS, bytes(DOC_BODY), DOC_NOW)).toBe(true);
  });

  it("accepts up to five minutes either way, and refuses anything older or newer (replays)", async () => {
    for (const skew of [-299, 0, 299])
      expect(
        await verifySlackRequest(DOC_SECRET, DOC_SIG, DOC_TS, bytes(DOC_BODY), DOC_NOW + skew * 1000),
      ).toBe(true);
    for (const skew of [-301, 301, 3600])
      expect(
        await verifySlackRequest(DOC_SECRET, DOC_SIG, DOC_TS, bytes(DOC_BODY), DOC_NOW + skew * 1000),
      ).toBe(false);
  });

  it("refuses a missing, malformed or wrongly versioned signature", async () => {
    for (const header of [
      null,
      undefined,
      "",
      "v0=",
      "v0=zz",
      DOC_SIG.slice(3),
      `v1=${DOC_SIG.slice(3)}`,
      `sha256=${DOC_SIG.slice(3)}`,
      `${DOC_SIG}00`,
    ])
      expect(await verifySlackRequest(DOC_SECRET, header, DOC_TS, bytes(DOC_BODY), DOC_NOW)).toBe(false);
  });

  it("refuses a missing or non-numeric timestamp", async () => {
    for (const ts of [null, undefined, "", "abc", "1531420618.5", " 1531420618", "-1531420618"])
      expect(await verifySlackRequest(DOC_SECRET, DOC_SIG, ts, bytes(DOC_BODY), DOC_NOW)).toBe(false);
  });

  it("refuses a signature made for another timestamp (the timestamp is signed too)", async () => {
    const other = String(Number(DOC_TS) + 1);
    expect(await verifySlackRequest(DOC_SECRET, DOC_SIG, other, bytes(DOC_BODY), DOC_NOW)).toBe(false);
  });

  it("refuses the wrong secret, and an empty secret", async () => {
    expect(await verifySlackRequest("another secret", DOC_SIG, DOC_TS, bytes(DOC_BODY), DOC_NOW)).toBe(false);
    expect(await verifySlackRequest("", sign("", DOC_TS, DOC_BODY), DOC_TS, bytes(DOC_BODY), DOC_NOW)).toBe(
      false,
    );
  });

  it("refuses a body with one flipped byte", async () => {
    const tampered = new Uint8Array(bytes(DOC_BODY));
    tampered[5] = (tampered[5] ?? 0) ^ 1;
    expect(await verifySlackRequest(DOC_SECRET, DOC_SIG, DOC_TS, tampered.buffer, DOC_NOW)).toBe(false);
  });

  it("signs the raw bytes, not a re-encoded string (non-ASCII bodies)", async () => {
    const body = '{"type":"url_verification","challenge":"émoji ✓"}';
    const ts = DOC_TS;
    expect(await verifySlackRequest(DOC_SECRET, sign(DOC_SECRET, ts, body), ts, bytes(body), DOC_NOW)).toBe(
      true,
    );
  });
});
