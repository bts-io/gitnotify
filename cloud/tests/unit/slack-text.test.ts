import { describe, expect, it } from "vitest";
import { mrkdwn, parseCommand, SUBCOMMANDS } from "../../src/slack/text";

describe("mrkdwn", () => {
  it("escapes &, < and > (ampersand first, so nothing is escaped twice)", () => {
    expect(mrkdwn("a & b < c > d")).toBe("a &amp; b &lt; c &gt; d");
    expect(mrkdwn("&lt;")).toBe("&amp;lt;");
  });

  it("can't carry a mention, a broadcast or a link", () => {
    for (const evil of [
      "<!channel>",
      "<!here>",
      "<!everyone>",
      "<@U123ABC>",
      "<#C123|general>",
      "<https://x.test|click>",
    ]) {
      const out = mrkdwn(evil);
      expect(out).not.toMatch(/[<>]/);
      expect(out.startsWith("&lt;")).toBe(true);
    }
  });

  it("makes one trimmed line", () => {
    expect(mrkdwn("  fix:\n\tthe   thing \r\n")).toBe("fix: the thing");
  });

  it("clips before escaping, so no entity is cut in half", () => {
    const long = mrkdwn("x".repeat(500));
    expect(long).toHaveLength(200);
    expect(long.endsWith("…")).toBe(true);
    expect(mrkdwn("x".repeat(50), 10)).toBe(`${"x".repeat(9)}…`);
    const amps = mrkdwn("&".repeat(300));
    expect(amps).toBe(`${"&amp;".repeat(199)}…`);
    expect(amps).not.toMatch(/&(?!amp;|lt;|gt;)/);
  });

  it("treats null and undefined as empty", () => {
    expect(mrkdwn(null)).toBe("");
    expect(mrkdwn(undefined)).toBe("");
  });
});

describe("parseCommand", () => {
  it("an empty text is help", () => {
    for (const t of [undefined, null, "", "   ", "\n"])
      expect(parseCommand(t)).toEqual({ sub: "help", args: [] });
  });

  it("recognises every subcommand, case-insensitively, with the rest as arguments", () => {
    for (const sub of SUBCOMMANDS) expect(parseCommand(sub)).toEqual({ sub, args: [] });
    expect(parseCommand("STATUS")).toEqual({ sub: "status", args: [] });
    expect(parseCommand("  notify   dm ")).toEqual({ sub: "notify", args: ["dm"] });
    expect(parseCommand("digest\tme\npreview")).toEqual({ sub: "digest", args: ["me", "preview"] });
  });

  it("anything else is unknown (never echoed back)", () => {
    for (const t of ["frobnicate", "<!channel>", "statuses", "forget", "help-me"])
      expect(parseCommand(t).sub).toBe("unknown");
  });

  it("lists exactly the nine subcommands of #6, in order", () => {
    expect([...SUBCOMMANDS]).toEqual([
      "connect",
      "setup",
      "status",
      "repair",
      "link",
      "notify",
      "digest",
      "forget-me",
      "help",
    ]);
  });
});
