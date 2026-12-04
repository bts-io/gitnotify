import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { describe, expect, it } from "vitest";
import { cases } from "../../scripts/golden/cases";
import { type GoldenCase, runCase, serialise } from "../../scripts/golden/run";

/**
 * The golden cases (tests/golden/README.md): the Worker must reproduce every one exactly, and the self-hosted copy
 * must be the same bytes. `bun run golden:export` regenerates both after an intended change.
 */

const golden = join(import.meta.dirname, "../golden");
const selfhosted = join(import.meta.dirname, "../../../selfhosted/tests/golden");

// Case names use "/" on every system, so the listed paths do too.
function files(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true, recursive: true })
    .filter((e) => e.isFile() && e.name.endsWith(".json"))
    .map((e) => relative(dir, join(e.parentPath, e.name)).split(sep).join("/"))
    .sort();
}

const all = files(golden);

describe("golden cases", () => {
  it("exist in every area", () => {
    for (const area of ["core", "discord", "slack", "telegram"])
      expect(all.filter((f) => f.startsWith(`${area}/`)).length).toBeGreaterThan(0);
  });

  it("match the case definitions and inputs", () => {
    const defined = cases();
    expect(new Set(defined.map((c) => `${c.name}.json`))).toEqual(new Set(all));
    for (const c of defined) {
      const stored = JSON.parse(readFileSync(join(golden, `${c.name}.json`), "utf8")) as GoldenCase;
      expect(JSON.parse(JSON.stringify(c.input)), c.name).toEqual(stored.input);
    }
  });

  it.each(all)("%s", async (file) => {
    const text = readFileSync(join(golden, file), "utf8");
    const c = JSON.parse(text) as GoldenCase;
    expect(`${c.name}.json`).toBe(file);
    // The file is exactly what the export writes, so a hand edit shows up here.
    expect(serialise(c)).toBe(text);
    const actual = await runCase(c.kind, c.input);
    // Compared as serialised JSON: member order counts too (it drives the order reviewers are shown in).
    expect(JSON.stringify(actual)).toBe(JSON.stringify(c.output));
  });

  it.skipIf(!existsSync(join(import.meta.dirname, "../../../selfhosted/Cargo.toml")))(
    "are copied byte for byte to selfhosted/tests/golden",
    () => {
      expect(files(selfhosted)).toEqual(all);
      for (const f of [...all, "README.md"])
        expect(readFileSync(join(selfhosted, f), "utf8")).toBe(readFileSync(join(golden, f), "utf8"));
    },
  );
});
