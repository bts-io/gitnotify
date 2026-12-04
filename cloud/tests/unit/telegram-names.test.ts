import { describe, expect, it } from "vitest";
import { MAX_TOPIC_NAME, TOPIC_COLORS, topicName } from "../../src/telegram/names";

describe("topicName", () => {
  it("names a topic `<repo> · <kind>` from the part after the owner", () => {
    expect(topicName("h1n054ur/PingFlare", "activity")).toBe("PingFlare · activity");
    expect(topicName("h1n054ur/PingFlare", "deploys")).toBe("PingFlare · deploys");
  });

  it("takes the whole string when there is no owner, and collapses whitespace", () => {
    expect(topicName("  lone   repo ", "activity")).toBe("lone repo · activity");
  });

  it("keeps a long name within Telegram's 128 characters, clipping the repository part with an ellipsis", () => {
    const name = topicName(`o/${"x".repeat(300)}`, "deploys");
    expect(name.length).toBe(MAX_TOPIC_NAME);
    expect(name.endsWith("… · deploys")).toBe(true);
  });

  it("uses two of the six icon colours createForumTopic accepts", () => {
    const allowed = [0x6fb9f0, 0xffd67e, 0xcb86db, 0x8eee98, 0xff93b2, 0xfb6f5f];
    expect(allowed).toContain(TOPIC_COLORS.activity);
    expect(allowed).toContain(TOPIC_COLORS.deploys);
    expect(TOPIC_COLORS.activity).not.toBe(TOPIC_COLORS.deploys);
  });
});
