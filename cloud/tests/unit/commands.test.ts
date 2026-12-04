import { describe, expect, it } from "vitest";
import { COMMANDS, canManage, permissionNames } from "../../src/discord/commands";

describe("commands", () => {
  it("are guild-only, and only what is implemented so far", () => {
    expect(COMMANDS.map((c) => c.name)).toEqual([
      "gitnotify",
      "setup",
      "github",
      "link",
      "notify",
      "digest",
      "forget-me",
    ]);
    for (const c of COMMANDS) expect(c).toMatchObject({ contexts: [0], integration_types: [0] });
    expect(COMMANDS[0].options.map((o) => o.name)).toEqual(["status", "help", "repair", "access", "people"]);
  });

  it("reads Manage Server (or Administrator) from a permission bitfield", () => {
    expect(canManage("32")).toBe(true);
    expect(canManage("8")).toBe(true);
    expect(canManage("2048")).toBe(false);
    expect(canManage(undefined)).toBe(false);
    expect(canManage("junk")).toBe(false);
  });

  it("names the bot's relevant permissions", () => {
    expect(permissionNames("0")).toEqual([]);
    expect(permissionNames("805391376")).toEqual([
      "Manage Channels",
      "Manage Roles",
      "Manage Webhooks",
      "View Channel",
      "Send Messages",
      "Embed Links",
      "Read Message History",
    ]);
  });
});
