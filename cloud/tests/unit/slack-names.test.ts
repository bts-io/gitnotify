import { describe, expect, it } from "vitest";
import { channelName, MAX_CHANNEL_NAME, NAME_ATTEMPTS } from "../../src/slack/names";

const VALID = /^[a-z0-9_-]{1,80}$/;

describe("Slack channel names for /gitnotify setup", () => {
  it("is gn-<repo>-<kind>, from the part after the owner, lowercased", () => {
    expect(channelName("h1n054ur/PingFlare", "activity")).toBe("gn-pingflare-activity");
    expect(channelName("h1n054ur/PingFlare", "deploys")).toBe("gn-pingflare-deploys");
    expect(channelName("justname", "activity")).toBe("gn-justname-activity");
  });

  it("keeps digits, hyphens and underscores, turns every other run into one hyphen", () => {
    expect(channelName("o/My.Repo_Name", "activity")).toBe("gn-my-repo_name-activity");
    expect(channelName("o/a..b--c", "deploys")).toBe("gn-a-b-c-deploys");
    expect(channelName("o/.hidden.", "activity")).toBe("gn-hidden-activity");
  });

  it("drops accents, and falls back to `repo` when nothing usable is left", () => {
    expect(channelName("o/Café", "activity")).toBe("gn-cafe-activity");
    expect(channelName("o/日本", "activity")).toBe("gn-repo-activity");
    expect(channelName("o/___", "activity")).toBe("gn-repo-activity");
  });

  it("never passes 80 characters, keeping the kind and dropping a hyphen left at the cut", () => {
    const long = channelName(`o/${"a".repeat(200)}`, "activity");
    expect(long).toHaveLength(MAX_CHANNEL_NAME);
    expect(long.startsWith("gn-a")).toBe(true);
    expect(long.endsWith("aaa-activity")).toBe(true);
    // 68 characters fit before "-activity": the 68th is a hyphen, so the name ends at the 67 x's.
    expect(channelName(`o/${"x".repeat(67)}-yyyy`, "activity")).toBe(`gn-${"x".repeat(67)}-activity`);
  });

  it("numbers later attempts before the kind, still inside 80 characters", () => {
    expect(channelName("o/PingFlare", "activity", 1)).toBe(channelName("o/PingFlare", "activity"));
    expect(channelName("o/PingFlare", "activity", 2)).toBe("gn-pingflare-2-activity");
    expect(channelName("o/PingFlare", "deploys", NAME_ATTEMPTS)).toBe(
      `gn-pingflare-${NAME_ATTEMPTS}-deploys`,
    );
    const long = channelName(`o/${"b".repeat(200)}`, "deploys", 3);
    expect(long.length).toBeLessThanOrEqual(MAX_CHANNEL_NAME);
    expect(long.endsWith("b-3-deploys")).toBe(true);
  });

  it("always gives a name Slack accepts", () => {
    const names = [
      "o/A B C",
      "o/-x-",
      "o/🚀rocket",
      "O/UPPER",
      "o/a/b",
      "",
      "o/" + "z".repeat(90),
      "o/x_y-z.1",
    ];
    for (const n of names)
      for (const kind of ["activity", "deploys"] as const)
        for (let attempt = 1; attempt <= NAME_ATTEMPTS; attempt++)
          expect(channelName(n, kind, attempt), `${n} ${kind} ${attempt}`).toMatch(VALID);
  });
});
