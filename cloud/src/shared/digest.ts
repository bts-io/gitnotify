import { buildDigest, type Digest, digestRows } from "../core/digest";
import { nextOccurrence, parseTimes, validTimeZone } from "../core/schedule";

/** The integration supplies only repositories it follows and a linked GitHub reader, if personal. */
export async function digestForRepos(
  db: D1Database,
  repoIds: number[],
  reader: string | undefined,
  sinceMs: number,
  now: number,
): Promise<Digest> {
  const rows = await digestRows(db, repoIds, sinceMs);
  return buildDigest({ now, since: sinceMs, ...(reader ? { reader } : {}), ...rows });
}

export type DueDigest = {
  id: number;
  tz: string;
  times: string;
  next_at: number | null;
};

/** Advance due schedules before enqueueing. Only the caller that claims the old slot sends it. */
export async function queueScheduledDigests(
  rows: DueDigest[],
  advance: (row: DueDigest, next: number) => Promise<boolean>,
  enqueue: (row: DueDigest) => Promise<void>,
  now = Date.now(),
): Promise<number> {
  let queued = 0;
  for (const row of rows) {
    const next = nextOccurrence(now, row.tz, JSON.parse(row.times) as string[]);
    if (!(await advance(row, next))) continue;
    await enqueue(row);
    queued++;
  }
  return queued;
}

/** A digest command's words, the same for every platform (Slack's `/gitnotify digest …`, Telegram's `/digest …`). */
export type DigestArgs = {
  sub: "team" | "me" | "email" | "off" | "preview" | "usage";
  /** The time zone as typed (team, me). */
  tz: string;
  /** Parsed local times, default 09:00; undefined when any part isn't a time (team, me). */
  times: string[] | undefined;
  via: "dm" | "email";
  /** off: which digest. */
  which?: "me" | "team" | "email";
  /** email: the relay address as typed. */
  url?: string;
};

/** Moved from src/slack/digest.ts (T5 of #7). The url is returned as typed: Slack strips its own `<…|label>`. */
export function parseDigestArgs(args: string[]): DigestArgs {
  const first = args[0]?.toLowerCase();
  const sub =
    first === "team" || first === "me" || first === "email" || first === "off" || first === "preview"
      ? first
      : "usage";
  const rest = args.slice(2);
  const last = rest.at(-1)?.toLowerCase();
  const via = sub === "me" && last === "email" ? "email" : "dm";
  if (sub === "me" && (last === "email" || last === "dm")) rest.pop();
  const which = args[1]?.toLowerCase();
  return {
    sub,
    tz: sub === "team" || sub === "me" ? (args[1] ?? "") : "",
    times: parseTimes(rest.length ? rest.join(", ") : "09:00"),
    via,
    ...(sub === "off" && (which === "team" || which === "me" || which === "email") ? { which } : {}),
    ...(sub === "email" && args[1] ? { url: args[1] } : {}),
  };
}

export function canonicalZone(tz: string): string | undefined {
  return validTimeZone(tz)
    ? new Intl.DateTimeFormat("en", { timeZone: tz }).resolvedOptions().timeZone
    : undefined;
}
