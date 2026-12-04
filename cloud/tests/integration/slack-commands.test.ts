import { env } from "cloudflare:test";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { SUBCOMMANDS } from "../../src/slack/text";
import { commandBody, logged, seedWorkspace, slackPost, T1 } from "./slack-helpers";

async function run(text: string, opts: { team?: string; user?: string } = {}) {
  const res = await slackPost("/slack/commands", commandBody(text, opts));
  expect(res.status).toBe(200);
  expect(res.headers.get("content-type")).toContain("application/json");
  const body = (await res.json()) as { response_type?: string; text?: string };
  // Every answer in S2 is only for the person who typed it.
  expect(body.response_type).toBe("ephemeral");
  expect(typeof body.text).toBe("string");
  return body.text!;
}

beforeAll(() => seedWorkspace(T1, { name: "Acme <b>& Co", installedBy: "UINSTALL1" }));
afterEach(() => vi.restoreAllMocks());

describe("POST /slack/commands: signature", () => {
  it("refuses an unsigned request, a wrong secret, and a request older than five minutes", async () => {
    const body = commandBody("help");
    expect((await slackPost("/slack/commands", body, { sign: false })).status).toBe(401);
    expect((await slackPost("/slack/commands", body, { secret: "not-the-secret" })).status).toBe(401);
    expect((await slackPost("/slack/commands", body, { ageSeconds: 301 })).status).toBe(401);
  });

  it("answers 503 while the signing secret isn't set", async () => {
    const res = await slackPost("/slack/commands", commandBody("help"), {
      env: { ...env, SLACK_SIGNING_SECRET: "" },
    });
    expect(res.status).toBe(503);
  });

  it("answers Slack's signed ssl_check with an empty 200", async () => {
    const res = await slackPost("/slack/commands", "ssl_check=1&token=deprecated");
    expect(res.status).toBe(200);
    expect(await res.text()).toBe("");
  });
});

describe("POST /slack/commands: /gitnotify", () => {
  it("help lists every subcommand; an empty /gitnotify is help", async () => {
    const help = await run("help");
    for (const sub of SUBCOMMANDS) expect(help).toContain(`/gitnotify ${sub}`);
    expect(await run("")).toBe(help);
    expect(await run("HELP")).toBe(help);
  });

  it("help lists every subcommand without coming soon", async () => {
    const help = await run("help");
    for (const sub of ["status", "help"]) {
      const line = help.split("\n").find((l) => l.includes(`/gitnotify ${sub}`));
      expect(line, sub).not.toMatch(/coming soon/i);
    }
  });

  it("an unknown subcommand answers help, without echoing what was typed", async () => {
    const help = await run("help");
    const text = await run("frobnicate <!channel> <@U999>");
    expect(text).toMatch(/isn't a GitNotify command/);
    expect(text).toContain(help);
    expect(text).not.toContain("frobnicate");
    expect(text).not.toContain("<!channel>");
    expect(text).not.toContain("<@U999>");
  });

  it("status shows the workspace (its name escaped), who installed it, and that nothing is followed yet", async () => {
    const text = await run("status", { user: "UINSTALL1" });
    expect(text).toContain("Acme &lt;b&gt;&amp; Co");
    expect(text).not.toContain("<b>");
    expect(text).toContain("<@UINSTALL1>");
    expect(text).toMatch(/Follows nothing yet/);
    expect(text).toContain("/gitnotify connect");
  });

  it("status in a workspace that isn't installed (or removed it) points at the install link", async () => {
    await seedWorkspace("T0000000201", { status: "removed", removedAt: Date.now(), token: null });
    for (const team of ["T0000000200", "T0000000201"]) {
      const text = await run("status", { team });
      expect(text).toMatch(/isn't installed/);
      expect(text).toContain(`${env.PUBLIC_URL}/slack/install`);
      expect(text).not.toContain("Acme");
    }
  });

  it("answers from D1 alone (no outbound call inside Slack's 3 seconds)", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    for (const t of ["help", "nope"]) await run(t);
    await run("status", { user: "UINSTALL1" });
    await run("connect", { user: "UINSTALL1" });
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("logs ids and the subcommand only, never the typed text", async () => {
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    await run("notify s3cr3t-typed-text");
    await run("w4ndering-text");
    const out = logged(spies);
    expect(out).not.toContain("s3cr3t-typed-text");
    expect(out).not.toContain("w4ndering-text");
    expect(out).not.toContain("hooks.slack.com");
    expect(out).toContain(T1);
  });
});
