import { describe, expect, it } from "vitest";
import { COMMANDS, html, LIVE_COMMANDS, parseCommand } from "../../src/telegram/text";

const BOT = "gitnotify_app_bot";
const WJ = "⁠";
/** A message as Telegram sends it: the command is a bot_command entity at offset 0. */
const cmd = (text: string) => {
  const first = text.split(/\s/)[0] ?? "";
  return { text, entities: [{ type: "bot_command", offset: 0, length: first.length }] };
};

describe("html", () => {
  it("escapes &, < and > for Telegram's HTML", () => {
    expect(html("a < b && c > d")).toBe("a &lt; b &amp;&amp; c &gt; d");
    expect(html("<b>bold</b>")).toBe("&lt;b&gt;bold&lt;/b&gt;");
  });

  it("puts a word joiner after every @, so a title can't mention anyone", () => {
    expect(html("ping @alice and @bob")).toBe(`ping @${WJ}alice and @${WJ}bob`);
  });

  it("makes one line, trims, and clips to max with an ellipsis before escaping", () => {
    expect(html("  two\n\nlines \t here ")).toBe("two lines here");
    expect(html("abcdefghij", 5)).toBe("abcd…");
    // Clipping counts the raw text, so an escape is never cut in half.
    expect(html("&&&&&&", 3)).toBe("&amp;&amp;…");
  });

  it("turns null and undefined into an empty string", () => {
    expect(html(null)).toBe("");
    expect(html(undefined)).toBe("");
  });
});

describe("parseCommand", () => {
  it("reads a plain command, unaddressed", () => {
    expect(parseCommand(cmd("/help"), BOT)).toEqual({ name: "help", addressed: false, args: [] });
  });

  it("reads a command addressed to this bot, with its arguments", () => {
    expect(parseCommand(cmd(`/status@${BOT} now please`), BOT)).toEqual({
      name: "status",
      addressed: true,
      args: ["now", "please"],
    });
  });

  it("compares the command and the bot username case-insensitively", () => {
    expect(parseCommand(cmd("/HELP@GitNotify_App_Bot"), BOT)).toEqual({
      name: "help",
      addressed: true,
      args: [],
    });
  });

  it("returns null for a command addressed to another bot", () => {
    expect(parseCommand(cmd("/help@otherbot"), BOT)).toBeNull();
  });

  it("returns null when the message doesn't start with a bot_command entity", () => {
    expect(parseCommand({ text: "hello /help" }, BOT)).toBeNull();
    expect(
      parseCommand({ text: "hello /help", entities: [{ type: "bot_command", offset: 6, length: 5 }] }, BOT),
    ).toBeNull();
    expect(
      parseCommand({ text: "/help", entities: [{ type: "bold", offset: 0, length: 5 }] }, BOT),
    ).toBeNull();
    expect(parseCommand({}, BOT)).toBeNull();
  });

  it("knows start, forget_me and unknown commands", () => {
    expect(parseCommand(cmd("/start"), BOT)?.name).toBe("start");
    expect(parseCommand(cmd("/forget_me"), BOT)?.name).toBe("forget_me");
    expect(parseCommand(cmd(`/nope@${BOT}`), BOT)).toEqual({ name: "unknown", addressed: true, args: [] });
    expect(parseCommand(cmd("/nope"), BOT)).toEqual({ name: "unknown", addressed: false, args: [] });
  });
});

describe("command lists", () => {
  it("has the plan's commands, help last, and every command live since T5", () => {
    expect(COMMANDS).toEqual([
      "connect",
      "setup",
      "status",
      "repair",
      "link",
      "notify",
      "digest",
      "forget_me",
      "help",
    ]);
    expect([...LIVE_COMMANDS]).toEqual([...COMMANDS]);
    for (const c of COMMANDS) expect(c).toMatch(/^[a-z0-9_]{1,32}$/);
  });
});
