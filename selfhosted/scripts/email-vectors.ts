// Run from cloud/: bun ../selfhosted/scripts/email-vectors.ts
// Writes tests/vectors/email.json: what the Worker's email code produces for fixed inputs, so the Rust port can be
// held to it byte for byte (subject, HTML and plain text of renderEmail, the relay's signature, the payload body,
// canonicalZone, relayUrlProblem and explainRelay).
import { renderEmail } from "../../cloud/relay/src/render.ts";
import { canonicalZone, parseDigestArgs } from "../../cloud/src/shared/digest.ts";
import { explainRelay, relayUrlProblem } from "../../cloud/src/shared/email.ts";

const read = async (name: string) =>
  (await Bun.file(new URL(`../tests/golden/telegram/${name}.json`, import.meta.url)).json()).input;
const team = await read("digest-team");
const personal = await read("digest-personal");

const HOUR = 3_600_000;
const at = 1790251200000;
const incident = (n: number, extra: Record<string, unknown> = {}) => ({
  id: n,
  repo: "h1n054ur/PingFlare",
  kind: n % 2 ? "ci" : "deploy",
  scope: n % 2 ? "main" : "production",
  ...(n % 3 === 0 ? { label: `Deploy <${n}> & "co"` } : {}),
  ...(n % 4 === 0 ? { owner: "o'brien" } : {}),
  ...(n % 5 === 0 ? { pr: n, prUrl: n === 5 ? "http://github.com/x/y/pull/5" : `https://github.com/x/y/pull/${n}` } : {}),
  failures: n,
  openedAt: at - n * 7 * HOUR,
  yours: false,
  ...extra,
});

const payloads: Record<string, unknown> = {
  "team-four-sections": { version: 1, platform: "discord", kind: "digest", reader: "h1n054ur", tz: team.tz, slot: team.slot, digest: team.digest },
  "slack-digest": { version: 1, platform: "slack", kind: "digest", reader: "h1n054ur", tz: team.tz, slot: team.slot, digest: team.digest },
  "telegram-digest": { version: 1, platform: "telegram", kind: "digest", reader: "h1n054ur", tz: team.tz, slot: team.slot, digest: team.digest },
  "personal-sydney": { version: 1, platform: "discord", kind: "digest", reader: "h1n054ur", tz: personal.tz, slot: personal.slot, digest: personal.digest },
  "test-utc": { version: 1, platform: "discord", kind: "test", reader: "h1n054ur", tz: "UTC", slot: at },
  "test-gmt-5": { version: 1, platform: "discord", kind: "test", reader: "o'brien <x>", tz: "Etc/GMT-5", slot: at },
  "slack-test": { version: 1, platform: "slack", kind: "test", reader: "h1n054ur", tz: "UTC", slot: at },
  "telegram-test": { version: 1, platform: "telegram", kind: "test", reader: "h1n054ur", tz: "UTC", slot: at },
  "missing-platform": { version: 1, kind: "test", reader: "h1n054ur", tz: "UTC", slot: at },
  "all-fixed-evening": {
    version: 1,
    platform: "discord",
    kind: "digest",
    reader: "mark",
    tz: "Europe/London",
    slot: Date.UTC(2026, 9, 26, 18, 30),
    digest: {
      at: Date.UTC(2026, 9, 26, 18, 30),
      since: Date.UTC(2026, 9, 25, 18, 30),
      reader: "mark",
      open: [],
      resolved: [incident(1, { resolvedAt: Date.UTC(2026, 9, 26, 12), resolvedNumber: 61, yours: true }), incident(2, { resolvedAt: Date.UTC(2026, 9, 26, 13), yours: true })],
      reviews: [],
      changes: [],
    },
  },
  "one-thing-team": {
    version: 1,
    platform: "discord",
    kind: "digest",
    reader: "h1n054ur",
    tz: "Etc/GMT-5",
    slot: at,
    digest: { at, since: at - 24 * HOUR, open: [incident(4)], resolved: [], reviews: [], changes: [] },
  },
  "twelve-broken-and-more": {
    version: 1,
    platform: "discord",
    kind: "digest",
    reader: "h1n054ur",
    tz: "Etc/GMT-5",
    slot: at,
    digest: {
      at,
      since: at - 24 * HOUR,
      open: Array.from({ length: 12 }, (_, k) => incident(k + 1)),
      resolved: [],
      reviews: Array.from({ length: 3 }, (_, k) => ({
        repo: "h1n054ur/PingFlare",
        number: 20 + k,
        title: `Fix <b>${k}</b> & 'quote' 日本 🌍`,
        url: k === 1 ? "https://gitlab.com/x/y/merge_requests/1" : `https://github.com/h1n054ur/PingFlare/pull/${20 + k}`,
        author: "mark",
        people: ["h1n054ur", "arsh"],
        since: at - (k + 1) * 50 * HOUR,
      })),
      changes: [],
    },
  },
};

const emails = Object.entries(payloads).map(([name, payload]) => ({
  name,
  payload,
  body: JSON.stringify(payload),
  ...renderEmail(payload as Parameters<typeof renderEmail>[0]),
}));

const secret = "fake-relay-secret-made-for-tests";
const signatures = [];
for (const [ts, id, body] of [
  ["1790251200", "digest:7:1790251200000", JSON.stringify(payloads["personal-sydney"])],
  ["1790251200", "test:800000000000000008:1790251200000", JSON.stringify(payloads["test-utc"])],
  ["999999999", "slack-digest:1:2", "{}"],
]) {
  const key = await crypto.subtle.importKey("raw", new TextEncoder().encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const sig = new Uint8Array(await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(`${ts}.${id}.${body}`)));
  signatures.push({ secret, ts, id, body, header: `v1=${[...sig].map((b) => b.toString(16).padStart(2, "0")).join("")}` });
}

const zones = ["UTC", "utc", "Etc/UTC", "GMT", "Etc/GMT-5", "etc/gmt-5", "europe/london", "Europe/London", "Mars/Olympus", "", " UTC"].map(
  (tz) => ({ tz, canonical: canonicalZone(tz) ?? null }),
);

const urls = [
  "not a url",
  "http://relay.example.com",
  "https://user:pw@relay.example.com",
  "https://relay.example.com:8443",
  "https://203.0.113.9",
  "https://[2001:db8::1]",
  "https://localhost",
  "https://relay",
  "https://relay.internal",
  "https://relay.home.arpa",
  "https://Relay.Example.com/path/",
  "https://relay.example.com",
].map((url) => ({ url, problem: relayUrlProblem(url) ?? null }));

const answers = [
  { status: 202 },
  { status: 301 },
  { status: 401 },
  { status: 404, error: "no recipient" },
  { status: 404, error: "not found" },
  { status: 503 },
  { status: 429 },
  { status: 502, reason: "550 mailbox unavailable" },
  { status: 502 },
  { status: 0, error: "timeout" },
  { status: 0, error: "unreachable" },
  { status: 418 },
].map((answer) => ({ answer, text: explainRelay(answer) }));

const args = [
  [],
  ["team", "Etc/GMT-5"],
  ["TEAM", "utc", "09:00", "21:00"],
  ["me", "Europe/London", "8:30", "email"],
  ["me", "Europe/London", "DM"],
  ["me", "UTC", "25:00"],
  ["me", "UTC", "1:00", "2:00", "3:00", "4:00", "5:00"],
  ["email"],
  ["email", "https://relay.example.com"],
  ["off"],
  ["off", "TEAM"],
  ["off", "nope"],
  ["preview"],
  ["weekly"],
].map((a) => ({ args: a, parsed: parseDigestArgs(a) }));

await Bun.write(
  new URL("../tests/vectors/email.json", import.meta.url),
  `${JSON.stringify({ emails, signatures, zones, urls, answers, args }, null, 2)}\n`,
);
console.log(`Wrote ${emails.length} Worker email vectors`);
