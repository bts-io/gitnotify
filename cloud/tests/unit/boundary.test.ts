import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

/** GitNotify core must not depend on any chat integration (Discord today, Slack next). */
function files(dir: string): string[] {
  return readdirSync(dir).flatMap((f) => {
    const p = join(dir, f);
    return statSync(p).isDirectory() ? files(p) : p.endsWith(".ts") ? [p] : [];
  });
}

describe("core/integration boundary", () => {
  it("nothing under src/core imports from src/discord (or mentions guilds)", () => {
    const offenders = files("src/core").flatMap((f) => {
      const text = readFileSync(f, "utf8");
      const bad = [...text.matchAll(/from\s+["']([^"']+)["']/g)]
        .map((m) => m[1]!)
        .filter((i) => /discord/i.test(i));
      return [
        ...bad.map((b) => `${f} imports ${b}`),
        ...(/guild/i.test(text) ? [`${f} mentions guilds`] : []),
      ];
    });
    expect(offenders).toEqual([]);
  });
});
