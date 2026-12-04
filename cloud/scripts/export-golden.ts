import { copyFileSync, existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { cases } from "./golden/cases";
import { runCase, serialise } from "./golden/run";

/**
 * Writes the golden cases (tests/golden/README.md) by running the Worker's own functions, then copies the same files
 * to selfhosted/tests/golden when the monorepo has that folder. Both folders are cleared of old cases first, so a
 * renamed case leaves nothing behind. Run with `bun run golden:export` from cloud/.
 */

const cloud = join(import.meta.dirname, "..");
const targets = [join(cloud, "tests/golden")];
if (existsSync(join(cloud, "../selfhosted/Cargo.toml")))
  targets.push(join(cloud, "../selfhosted/tests/golden"));

const AREAS = ["core", "discord", "slack", "telegram"];
for (const target of targets)
  for (const area of AREAS) rmSync(join(target, area), { recursive: true, force: true });

const seen = new Set<string>();
let count = 0;
for (const c of cases()) {
  if (seen.has(c.name)) throw new Error(`duplicate golden case ${c.name}`);
  seen.add(c.name);
  const input = JSON.parse(JSON.stringify(c.input));
  const text = serialise({ ...c, input, output: await runCase(c.kind, input) });
  for (const target of targets) {
    const file = join(target, `${c.name}.json`);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, text);
  }
  count++;
}
for (const target of targets.slice(1))
  copyFileSync(join(targets[0]!, "README.md"), join(target, "README.md"));
console.log(`wrote ${count} golden cases to ${targets.length} folder(s)`);
