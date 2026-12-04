/**
 * Digest times: local "HH:MM" times in an IANA time zone, turned into UTC instants with the runtime's Intl data, so
 * daylight-saving changes are handled without a table of offsets. Pure.
 */

const HHMM = /^([01]?\d|2[0-3]):([0-5]\d)$/;
export const MAX_TIMES = 4;

/** "9:00, 21:00" → ["09:00", "21:00"]; undefined when any part isn't a time or there are too many. */
export function parseTimes(input: string): string[] | undefined {
  const parts = input
    .split(/[,\s]+/)
    .map((p) => p.trim())
    .filter(Boolean);
  if (!parts.length || parts.length > MAX_TIMES) return undefined;
  const out: string[] = [];
  for (const p of parts) {
    const m = HHMM.exec(p);
    if (!m) return undefined;
    out.push(`${m[1]!.padStart(2, "0")}:${m[2]}`);
  }
  return [...new Set(out)].sort();
}

export function validTimeZone(tz: string): boolean {
  if (!tz || tz.length > 64) return false;
  try {
    new Intl.DateTimeFormat("en", { timeZone: tz });
    return true;
  } catch {
    return false;
  }
}

const formatters = new Map<string, Intl.DateTimeFormat>();

/** The wall-clock parts of an instant in a time zone. */
function wall(ms: number, tz: string) {
  let f = formatters.get(tz);
  if (!f) {
    f = new Intl.DateTimeFormat("en-US", {
      timeZone: tz,
      hourCycle: "h23",
      year: "numeric",
      month: "numeric",
      day: "numeric",
      hour: "numeric",
      minute: "numeric",
      second: "numeric",
    });
    formatters.set(tz, f);
  }
  const p: Record<string, number> = {};
  for (const part of f.formatToParts(ms)) if (part.type !== "literal") p[part.type] = Number(part.value);
  return { y: p.year!, m: p.month!, d: p.day!, h: p.hour!, min: p.minute!, s: p.second! };
}

/** How far the zone is ahead of UTC at an instant, in ms. */
function offset(ms: number, tz: string): number {
  const w = wall(ms, tz);
  return Date.UTC(w.y, w.m - 1, w.d, w.h, w.min, w.s) - Math.floor(ms / 1000) * 1000;
}

/** The instant a local date and time happens in a zone. A time skipped by a DST change lands just after the gap. */
export function localToUtc(y: number, m: number, d: number, h: number, min: number, tz: string): number {
  const guess = Date.UTC(y, m - 1, d, h, min);
  const first = guess - offset(guess, tz);
  return guess - offset(first, tz);
}

/** The next time strictly after `after` that one of the local times comes round in the zone. */
export function nextOccurrence(after: number, tz: string, times: string[]): number {
  const today = wall(after, tz);
  let best = Number.POSITIVE_INFINITY;
  for (let day = 0; day < 3; day++) {
    // Calendar arithmetic on the local date; Date.UTC normalises the 32nd into the 1st.
    const date = new Date(Date.UTC(today.y, today.m - 1, today.d + day));
    for (const t of times) {
      const [h, min] = t.split(":").map(Number);
      const at = localToUtc(date.getUTCFullYear(), date.getUTCMonth() + 1, date.getUTCDate(), h!, min!, tz);
      if (at > after && at < best) best = at;
    }
    if (best !== Number.POSITIVE_INFINITY) return best;
  }
  return best;
}

/** "09:00" in the reader's zone on the day of an instant, for headings ("Tuesday 09:00"). */
export function localLabel(ms: number, tz: string): string {
  return new Intl.DateTimeFormat("en-GB", {
    timeZone: tz,
    weekday: "long",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  }).format(ms);
}
