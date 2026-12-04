import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import ts from "typescript";
import { describe, expect, it } from "vitest";

const platforms = ["discord", "slack", "telegram"];

function files(dir: string): string[] {
  if (!existsSync(dir)) return [];
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    return entry.isDirectory() ? files(path) : /\.[cm]?tsx?$/.test(path) ? [path] : [];
  });
}

function imports(file: string, text: string): string[] {
  const source = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true);
  const out: string[] = [];
  function visit(node: ts.Node) {
    let specifier: ts.Node | undefined;
    if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) specifier = node.moduleSpecifier;
    else if (
      ts.isCallExpression(node) &&
      (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
        (ts.isIdentifier(node.expression) && node.expression.text === "require"))
    )
      specifier = node.arguments[0];
    else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument))
      specifier = node.argument.literal;
    else if (ts.isExternalModuleReference(node)) specifier = node.expression;
    if (specifier && ts.isStringLiteralLike(specifier)) out.push(specifier.text);
    ts.forEachChild(node, visit);
  }
  visit(source);
  return out;
}

function violations(file: string, text: string): string[] {
  const from = relative(resolve("src"), resolve(file)).split("/")[0];
  return imports(file, text).flatMap((specifier) => {
    const target = specifier.startsWith(".")
      ? relative(resolve("src"), resolve(dirname(file), specifier)).split("/")[0]
      : /(?:^|\/)(discord|slack|telegram)(?:\/|$)/.exec(specifier)?.[1];
    const forbidden = from === "core" ? [...platforms, "shared"] : platforms;
    return target && forbidden.includes(target) && from !== target ? [`${file} imports ${specifier}`] : [];
  });
}

describe("platform and shared boundaries", () => {
  it("platforms never import each other and shared code and core never import platforms", () => {
    const offenders = ["core", "shared", ...platforms].flatMap((folder) =>
      files(`src/${folder}`).flatMap((file) => violations(file, readFileSync(file, "utf8"))),
    );
    expect(offenders).toEqual([]);
  });

  it.each([
    ["slack", "discord"],
    ["telegram", "discord"],
    ["discord", "slack"],
    ["discord", "telegram"],
    ["shared", "discord"],
    ["shared", "slack"],
    ["shared", "telegram"],
    ["core", "discord"],
    ["core", "shared"],
    ["core", "slack"],
    ["core", "telegram"],
  ])("rejects imports from %s to %s even before the target folder exists", (from, to) => {
    expect(
      violations(`src/${from}/nested/example.ts`, `import type { Thing } from "../../${to}/store";`),
    ).toHaveLength(1);
  });

  it.each([
    'export { thing } from "../discord/store";',
    'export * from "../slack/store";',
    'const thing = import("../telegram/store");',
    'const thing = require("../discord/store");',
    'type Thing = import("../slack/store").Thing;',
    'import thing = require("../telegram/store");',
  ])("checks re-exports, dynamic imports and type imports: %s", (text) => {
    expect(violations("src/shared/example.ts", text)).toHaveLength(1);
  });

  it("allows integration-local imports and imports of core or shared code", () => {
    expect(
      violations(
        "src/discord/example.ts",
        `import { bot } from "./rest";
         import { proof } from "../shared/github";
         import { view } from "../core/incidents";`,
      ),
    ).toEqual([]);
    expect(violations("src/shared/example.ts", 'import { view } from "../core/incidents";')).toEqual([]);
  });
});
