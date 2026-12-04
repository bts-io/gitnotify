import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { Digest } from "../../src/core/digest";
import { buildDigest, type DigestInput } from "../../src/core/digest";
import { type IncidentRow, onRunCompleted } from "../../src/core/incidents";
import { applyPrFact, type PrFact, type PrState, prPhase } from "../../src/core/pr";
import { route } from "../../src/core/route";
import { applyRunFact, type RunFact, type RunState, runVisible } from "../../src/core/run";
import type { Intent, RepoSettings } from "../../src/core/types";
import { renderDigest } from "../../src/discord/digest";
import { code as discordCode, md } from "../../src/discord/message";
import { renderIntent, renderPr, renderRun } from "../../src/discord/render";
import { ownershipFollowUps } from "../../src/shared/ownership";
import { code as slackCode } from "../../src/slack/blocks";
import { renderSlackDigest } from "../../src/slack/digest";
import { renderSlackIntent } from "../../src/slack/intents";
import { renderSlackPr, renderSlackRun } from "../../src/slack/render";
import { mrkdwn } from "../../src/slack/text";
import { code as telegramCode } from "../../src/telegram/cards";
import { renderTelegramDigest } from "../../src/telegram/digest";
import { renderTelegramIntent } from "../../src/telegram/intents";
import { renderTelegramPr, renderTelegramRun } from "../../src/telegram/render";
import { html } from "../../src/telegram/text";

/**
 * The golden case runner: one function per case kind, each calling the Worker's own code on a case's input. The
 * export script writes what these return, the golden test checks the Worker still returns exactly that. The format
 * is documented in tests/golden/README.md, which a second implementation reads instead of this file.
 */

export type GoldenCase = { name: string; kind: string; description: string; input: unknown; output: unknown };

type Options = { interactive?: boolean; people?: string[] };
type Message = { platform: "discord" | "slack" | "telegram" };

/** The fixed clock every case runs under: code that reads the wall clock (follow-up facts' `at`) sees this. */
export const NOW = Date.parse("2026-09-24T12:00:00Z");

const MIGRATIONS = join(import.meta.dirname, "../../migrations");

/** A fresh SQLite database with the Worker's migrations, behind the few D1 calls core makes. */
function memoryD1(): { d1: D1Database; db: DatabaseSync } {
  const db = new DatabaseSync(":memory:");
  for (const file of readdirSync(MIGRATIONS)
    .filter((f) => f.endsWith(".sql"))
    .sort())
    db.exec(readFileSync(join(MIGRATIONS, file), "utf8"));
  const statement = (sql: string, args: unknown[] = []) => ({
    bind: (...next: unknown[]) => statement(sql, next),
    first: async <T>() => {
      const row = db.prepare(sql).get(...(args as never[]));
      return (row ? { ...row } : null) as T | null;
    },
    run: async () => ({ meta: { changes: Number(db.prepare(sql).run(...(args as never[])).changes) } }),
  });
  return { d1: { prepare: (sql: string) => statement(sql) } as unknown as D1Database, db };
}

function insert(db: DatabaseSync, table: string, row: Record<string, unknown>) {
  const columns = Object.keys(row);
  db.prepare(
    `INSERT INTO ${table} (${columns.join(", ")}) VALUES (${columns.map(() => "?").join(", ")})`,
  ).run(...(Object.values(row) as never[]));
}

const rows = (db: DatabaseSync, sql: string) =>
  db
    .prepare(sql)
    .all()
    .map((r) => ({ ...r }));

/** The input of a `core.apply` case: facts applied in order to one entity, from `state` (null: none yet). */
type ApplyInput =
  | { entity: "pr"; state: PrState | null; facts: PrFact[] }
  | { entity: "run"; state: RunState | null; ids: { runId: number; attempt: number }; facts: RunFact[] };

type IncidentInput = {
  now: number;
  runKey: string;
  state: RunState;
  incidents: (IncidentRow & { updated_at: number })[];
  merges: {
    sha: string;
    repo_id: number;
    pr: number;
    pr_url: string;
    merger: string | null;
    author: string;
    merged_at: number;
  }[];
};

type RenderInput = Message & { options?: Options };

const KINDS: Record<string, (input: never) => unknown | Promise<unknown>> = {
  "core.route": (i: {
    settings: RepoSettings | null;
    event: string;
    delivery: string;
    payload: unknown;
    now: number;
  }) => route(i.settings ?? undefined, i.event, i.payload, i.delivery, i.now),

  "core.apply": (i: ApplyInput) => {
    if (i.entity === "pr") {
      let s = i.state ?? undefined;
      for (const f of i.facts) s = applyPrFact(s, f);
      return s ? { state: s, phase: prPhase(s) } : { state: null };
    }
    let s = i.state ?? undefined;
    for (const f of i.facts) s = applyRunFact(s, f, i.ids);
    return s ? { state: s, visible: runVisible(s) } : { state: null };
  },

  "core.incident": async (i: IncidentInput) => {
    const { d1, db } = memoryD1();
    for (const r of i.incidents) insert(db, "incidents", r);
    for (const m of i.merges) insert(db, "merges", m);
    const outcome = await onRunCompleted(d1, i.state, i.runKey, i.now);
    return { outcome, incidents: rows(db, "SELECT * FROM incidents ORDER BY id") };
  },

  "core.ownership": (i: { row: IncidentRow; interaction: string; clicker: string; newOwner: string }) =>
    ownershipFollowUps(i.row, { interaction: i.interaction, clicker: i.clicker, newOwner: i.newOwner }),

  "core.digest": (i: DigestInput) => buildDigest(i),

  "render.pr": (i: RenderInput & { state: PrState }) =>
    i.platform === "discord"
      ? renderPr(i.state)
      : i.platform === "slack"
        ? renderSlackPr(i.state)
        : renderTelegramPr(i.state),

  "render.run": (i: RenderInput & { state: RunState }) =>
    (i.platform === "discord"
      ? renderRun(i.state, i.options)
      : i.platform === "slack"
        ? renderSlackRun(i.state, i.options)
        : renderTelegramRun(i.state, i.options)) ?? null,

  "render.intent": (i: RenderInput & { intent: Intent }) =>
    i.platform === "discord"
      ? renderIntent(i.intent, i.options)
      : i.platform === "slack"
        ? renderSlackIntent(i.intent, i.options)
        : renderTelegramIntent(i.intent, i.options),

  "render.digest": (i: Message & { digest: Digest; tz: string; slot: number }) => {
    const opts = { tz: i.tz, slot: i.slot };
    return i.platform === "discord"
      ? renderDigest(i.digest, opts)
      : i.platform === "slack"
        ? renderSlackDigest(i.digest, opts)
        : renderTelegramDigest(i.digest, opts);
  },

  "render.text": (i: Message & { fn: "text" | "code"; text: string; max?: number }) => {
    const text = { discord: md, slack: mrkdwn, telegram: html }[i.platform];
    const code = { discord: discordCode, slack: slackCode, telegram: telegramCode }[i.platform];
    return i.fn === "code" ? code(i.text, i.max) : text(i.text, i.max);
  },
};

/** Runs one case's input through the Worker, under the fixed clock, as plain JSON (absent fields dropped). */
export async function runCase(kind: string, input: unknown): Promise<unknown> {
  const fn = KINDS[kind];
  if (!fn) throw new Error(`unknown golden kind ${kind}`);
  const realNow = Date.now;
  Date.now = () => NOW;
  try {
    return JSON.parse(JSON.stringify(await fn(input as never)));
  } finally {
    Date.now = realNow;
  }
}

/** One case file's exact bytes. */
export function serialise(c: GoldenCase): string {
  return `${JSON.stringify(c, null, 2)}\n`;
}
