import { afterEach, describe, expect, it, vi } from "vitest";
import { RetryLater, slackApi } from "../../src/slack/api";

const TOKEN = "xoxb-unit-test-token";

function answers(...responses: Response[]) {
  const calls: { url: string; init: RequestInit | undefined }[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    calls.push({ url: String(input instanceof Request ? input.url : input), init });
    const next = responses.shift();
    if (!next) throw new Error("no more answers");
    return next;
  });
  return calls;
}
const ok = (data: Record<string, unknown>) =>
  new Response(JSON.stringify({ ok: true, ...data }), { headers: { "content-type": "application/json" } });
const limited = (after?: string) =>
  new Response(JSON.stringify({ ok: false, error: "ratelimited" }), {
    status: 429,
    headers: after === undefined ? {} : { "retry-after": after },
  });

afterEach(() => vi.restoreAllMocks());

describe("slackApi", () => {
  it("POSTs form fields to the Web API method with the bot token as a bearer header", async () => {
    const calls = answers(ok({ channel: { id: "C1" } }));
    const r = await slackApi(TOKEN, "conversations.create", { name: "gn-x-activity", is_private: true });
    expect(r).toMatchObject({ ok: true, channel: { id: "C1" } });
    expect(calls).toHaveLength(1);
    expect(calls[0]!.url).toBe("https://slack.com/api/conversations.create");
    expect(calls[0]!.init?.method).toBe("POST");
    const headers = new Headers(calls[0]!.init?.headers);
    expect(headers.get("authorization")).toBe(`Bearer ${TOKEN}`);
    expect(headers.get("content-type")).toMatch(/^application\/x-www-form-urlencoded/);
    const body = new URLSearchParams(String(calls[0]!.init?.body));
    expect(body.get("name")).toBe("gn-x-activity");
    expect(body.get("is_private")).toBe("true");
    expect(body.get("token")).toBeNull();
  });

  it("returns Slack's own refusals (ok false) without throwing", async () => {
    answers(new Response(JSON.stringify({ ok: false, error: "name_taken" })));
    expect(await slackApi(TOKEN, "conversations.create", { name: "x" })).toEqual({
      ok: false,
      error: "name_taken",
    });
  });

  it("answers a body that isn't JSON as ok false with error bad_response", async () => {
    answers(new Response("<html>oops</html>", { status: 200 }));
    expect(await slackApi(TOKEN, "users.info", { user: "U1" })).toEqual({ ok: false, error: "bad_response" });
  });

  it("waits out a short 429 in place and retries", async () => {
    const calls = answers(limited("0"), ok({ user: { id: "U1" } }));
    expect(await slackApi(TOKEN, "users.info", { user: "U1" })).toMatchObject({ ok: true });
    expect(calls).toHaveLength(2);
  });

  it("gives up after three waits in place with RetryLater", async () => {
    const calls = answers(limited("0"), limited("0"), limited("0"), limited("0"));
    await expect(slackApi(TOKEN, "users.info", { user: "U1" })).rejects.toBeInstanceOf(RetryLater);
    expect(calls).toHaveLength(4);
  });

  it("throws RetryLater with Slack's delay when it is longer than the caller can wait", async () => {
    answers(limited("30"));
    const e = await slackApi(TOKEN, "conversations.create", { name: "x" }).catch((x: unknown) => x);
    expect(e).toBeInstanceOf(RetryLater);
    expect((e as RetryLater).name).toBe("RetryLater");
    expect((e as RetryLater).after).toBe(30);
    expect(String((e as Error).message)).not.toContain(TOKEN);
  });

  it("does not wait at all when maxWait is 0 (inside Slack's 3 seconds)", async () => {
    const calls = answers(limited("1"));
    const e = await slackApi(TOKEN, "users.info", { user: "U1" }, { maxWait: 0 }).catch((x: unknown) => x);
    expect((e as RetryLater).after).toBe(1);
    expect(calls).toHaveLength(1);
  });

  it("treats a 429 without Retry-After as 5 seconds", async () => {
    answers(limited());
    const e = await slackApi(TOKEN, "users.info", { user: "U1" }, { maxWait: 0 }).catch((x: unknown) => x);
    expect((e as RetryLater).after).toBe(5);
  });

  it("turns a 5xx into RetryLater(30)", async () => {
    answers(new Response("busy", { status: 503 }));
    const e = await slackApi(TOKEN, "conversations.invite", { channel: "C1", users: "U1" }).catch(
      (x: unknown) => x,
    );
    expect(e).toBeInstanceOf(RetryLater);
    expect((e as RetryLater).after).toBe(30);
  });
});
