import type { Digest, DigestIncident, DigestPr, Payload } from "./types";

/**
 * The "Ember" theme: GitNotify's dark, amber-accented digest (design prototype 05 on #3). Table-based HTML with
 * inline styles, because that is what email clients render; plus a plain-text alternative. Restyle freely: this
 * file is yours. Everything from GitHub is escaped, and only https://github.com/ links are ever made.
 */

export type Palette = {
  page: string;
  card: string;
  amber: string;
  tile: string;
  text: string;
  muted: string;
  line: string;
};

export const PALETTES: Record<string, Palette> = {
  // The default (Hani, 2026-09-24): prototype 05's card on a light page, with brighter small text for contrast.
  ember: {
    page: "#F3EEE4",
    card: "#1B2029",
    amber: "#F6B956",
    tile: "#453724",
    text: "#F9FAFC",
    muted: "#C9CFD9",
    line: "#2C384A",
  },
  // Design prototype 05 ("Incident Room") exactly: a blue-slate card on a near-black page.
  prototype: {
    page: "#101319",
    card: "#1B2029",
    amber: "#F6B956",
    tile: "#453724",
    text: "#F9FAFC",
    muted: "#A8B0BE",
    line: "#2C384A",
  },
  // The same layout and amber, with the slate swapped for warm charcoal: no grey, one warm family.
  warm: {
    page: "#0E0B08",
    card: "#1C1712",
    amber: "#F6B956",
    tile: "#3E2F1C",
    text: "#FBF7F0",
    muted: "#CDBFA9",
    line: "#35291C",
  },
  // Warm charcoal on a light page, for inboxes that sit light.
  warmLight: {
    page: "#F1EBE0",
    card: "#1C1712",
    amber: "#F6B956",
    tile: "#3E2F1C",
    text: "#FBF7F0",
    muted: "#CDBFA9",
    line: "#35291C",
  },
};

let C: Palette = PALETTES.ember!;
const PER_SECTION = 10;

export function renderEmail(
  p: Payload,
  palette: Palette = PALETTES.ember!,
): { subject: string; html: string; text: string } {
  C = palette;
  if (p.kind === "test" || !p.digest) return test(p);
  const d = p.digest;
  const when = local(p.slot, p.tz);
  const part = hourIn(p.slot, p.tz) < 12 ? "Morning" : "Evening";
  const counts: [number, string][] = [
    [d.open.length, d.reader ? "Yours, broken" : "Broken"],
    [d.reviews.length, "Awaiting review"],
    [d.changes.length, "Changes requested"],
    [d.resolved.length, "Fixed"],
  ];
  const shown = counts.filter(([n]) => n > 0);
  const subject = `GitNotify: ${shown.map(([n, l]) => `${n} ${l.toLowerCase()}`).join(" · ")}`;

  const sections = [
    section(d.reader ? "Broken, and yours to fix" : "Broken", d.open, (i) => incidentRow(i, d.at)),
    section(d.reader ? "Waiting for your review" : "Waiting for review", d.reviews, (r) =>
      prRow(r, d.at, d.reader ? "asked of you" : `waiting on ${r.people.join(", ")}`),
    ),
    section(d.reader ? "Your PRs with changes requested" : "Changes requested", d.changes, (r) =>
      prRow(r, d.at, `changes requested by ${r.people.join(", ")}`),
    ),
    section("Fixed since the last digest", d.resolved, (i) => fixedRow(i)),
  ].join("");

  // At most three tiles to a row (as in the design); four become two rows of two, so a phone never clips them.
  const perRow = shown.length === 4 ? 2 : shown.length;
  const tile = ([n, l]: [number, string]) =>
    `<td width="${Math.floor(100 / perRow)}%" valign="top" style="padding:6px 8px 6px 0"><div style="background:${C.tile};border-radius:10px;padding:16px;min-height:62px"><div style="font-size:27px;font-weight:800;color:${C.amber};line-height:1">${String(n).padStart(2, "0")}</div><div style="color:${C.text};font-size:11px;font-weight:700;letter-spacing:0.5px;padding-top:8px">${esc(l.toUpperCase())}</div></div></td>`;
  const rows: string[] = [];
  for (let k = 0; k < shown.length; k += perRow)
    rows.push(
      `<tr>${shown
        .slice(k, k + perRow)
        .map(tile)
        .join("")}</tr>`,
    );
  const tiles = rows.join("");
  const preheader = shown.map(([n, l]) => `${n} ${l.toLowerCase()}`).join(", ");
  const html = shell(
    `GitNotify digest · ${when}`,
    preheader,
    `<tr><td style="padding:24px 34px 8px"><h1 style="margin:0;font-size:30px;line-height:1.14;letter-spacing:-1px;color:${C.text}">${esc(headline(d))}</h1><p style="margin:12px 0 0;color:${C.muted};font-size:14px;line-height:1.5">${part} digest · ${esc(when)} (${esc(p.tz)})</p></td></tr>
<tr><td style="padding:16px 34px 22px"><table role="presentation" width="100%" cellpadding="0" cellspacing="0">${tiles}</table></td></tr>
${sections}`,
    footer(p),
  );

  const text = [
    `GitNotify ${part.toLowerCase()} digest · ${when} (${p.tz})`,
    "",
    ...textSection("BROKEN", d.open, (i) => `${incidentTitle(i)} · ${incidentMeta(i, d.at)}`),
    ...textSection("WAITING FOR REVIEW", d.reviews, (r) => `${r.repo} #${r.number} ${r.title} · ${r.url}`),
    ...textSection("CHANGES REQUESTED", d.changes, (r) => `${r.repo} #${r.number} ${r.title} · ${r.url}`),
    ...textSection("FIXED", d.resolved, (i) => `${incidentTitle(i)} in ${i.repo}`),
    footerText(p),
  ].join("\n");
  return { subject, html, text };
}

function headline(d: Digest): string {
  const yours = d.open.length + d.reviews.length + d.changes.length;
  if (!yours) return "All fixed. Nice work.";
  if (d.reader) return yours === 1 ? "One thing needs you." : `${yours} things need you.`;
  return yours === 1 ? "One thing needs the team." : `${yours} things need the team.`;
}

function test(p: Payload) {
  const line = `Email digests for ${p.reader} will arrive at this address.`;
  return {
    subject: "GitNotify: email digests work",
    html: shell(
      "GitNotify relay test",
      line,
      `<tr><td style="padding:24px 34px 30px"><h1 style="margin:0;font-size:30px;line-height:1.14;letter-spacing:-1px;color:${C.text}">Email digests work.</h1><p style="margin:12px 0 0;color:${C.muted};font-size:14px;line-height:1.5">${esc(line)}</p></td></tr>`,
      footer(p),
    ),
    text: `Your GitNotify email digests work.\n${line}\n\n${footerText(p)}`,
  };
}

function shell(title: string, preheader: string, rows: string, foot: string): string {
  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="color-scheme" content="light dark"><title>${esc(title)}</title></head>
<body style="margin:0;padding:0;background:${C.page};font-family:Arial,Helvetica,sans-serif;color:${C.text}">
<div style="display:none;font-size:1px;color:${C.page};max-height:0;opacity:0;overflow:hidden">${esc(preheader)}</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="background:${C.page}"><tr><td align="center" style="padding:28px 12px">
<table role="presentation" width="600" cellpadding="0" cellspacing="0" style="width:100%;max-width:600px;background:${C.card};border-radius:18px;overflow:hidden">
<tr><td style="padding:28px 34px 8px"><div style="font-size:11px;letter-spacing:2px;font-weight:800;color:${C.amber}">GITNOTIFY  /  DIGEST</div></td></tr>
${rows}
<tr><td style="padding:22px 34px;background:${C.tile};font-size:11px;font-weight:700;letter-spacing:0.5px;line-height:1.7;color:${C.muted}">${foot}</td></tr></table></td></tr></table></body></html>`;
}

function section<T>(title: string, items: T[], row: (t: T) => string): string {
  if (!items.length) return "";
  const more = items.length - PER_SECTION;
  return `<tr><td style="padding:0 34px 26px"><div style="border-top:3px solid ${C.amber};padding-top:19px;font-size:12px;letter-spacing:1.5px;font-weight:800;color:${C.amber}">${esc(title.toUpperCase())}</div><table role="presentation" width="100%" cellpadding="0" cellspacing="0">${items
    .slice(0, PER_SECTION)
    .map(row)
    .join(
      "",
    )}</table>${more > 0 ? `<div style="font-size:12px;color:${C.muted};padding-top:10px">… and ${more} more</div>` : ""}</td></tr>`;
}

function row(title: string, url: string | undefined, meta: string): string {
  const link =
    url && isGitHub(url)
      ? `<a href="${esc(url)}" style="color:${C.text};text-decoration:none">${esc(title)}</a>`
      : esc(title);
  return `<tr><td style="padding:15px 0;border-bottom:1px solid ${C.line}"><div style="font-size:15px;font-weight:700;line-height:1.4">${link}</div><div style="font-size:12px;color:${C.muted};padding-top:5px;line-height:1.5">${esc(meta)}</div></td></tr>`;
}

const incidentTitle = (i: DigestIncident) =>
  i.kind === "ci" ? `CI on ${i.scope}` : (i.label ?? `Deploy to ${i.scope}`);
const incidentMeta = (i: DigestIncident, now: number) =>
  [
    i.repo,
    i.owner ? `owner ${i.owner}` : "",
    `broken ${ago(i.openedAt, now)}`,
    `${i.failures} failed run${i.failures === 1 ? "" : "s"}`,
    i.pr ? `from #${i.pr}` : "",
  ]
    .filter(Boolean)
    .join(" · ");
const incidentRow = (i: DigestIncident, now: number) => row(incidentTitle(i), i.prUrl, incidentMeta(i, now));
const fixedRow = (i: DigestIncident) =>
  row(
    incidentTitle(i),
    i.prUrl,
    [i.repo, i.resolvedNumber ? `fixed by run #${i.resolvedNumber}` : "fixed"].join(" · "),
  );
const prRow = (r: DigestPr, now: number, who: string) =>
  row(r.title, r.url, `${r.repo} · #${r.number} by ${r.author} · ${who} · ${ago(r.since, now)}`);

function textSection<T>(title: string, items: T[], line: (t: T) => string): string[] {
  if (!items.length) return [];
  return [title, ...items.slice(0, PER_SECTION).map((t) => `- ${line(t)}`), ""];
}

function footer(p: Payload): string {
  const [platform, command] = footerCopy(p);
  return `GitNotify${p.server ? ` · ${esc(p.server)}` : ""} · sent from your team's own domain<br>Change or stop it in ${platform} with <strong>${command}</strong>.`;
}
const footerText = (p: Payload) => {
  const [platform, command] = footerCopy(p);
  return `GitNotify${p.server ? ` · ${p.server}` : ""} · sent from your team's own domain. Change or stop it in ${platform} with ${command}.`;
};

function footerCopy(p: Payload): [string, string] {
  if (p.platform === "slack") return ["Slack", "/gitnotify digest me"];
  if (p.platform === "telegram") return ["Telegram", "/digest me"];
  return ["Discord", "/digest me"];
}

function ago(from: number, to: number): string {
  const minutes = Math.max(0, Math.round((to - from) / 60000));
  if (minutes < 60) return `${minutes}m`;
  const h = Math.floor(minutes / 60);
  return h < 48 ? `${h}h ${minutes % 60}m` : `${Math.floor(h / 24)}d ${h % 24}h`;
}

function local(ms: number, tz: string): string {
  try {
    return new Intl.DateTimeFormat("en-GB", {
      timeZone: tz,
      weekday: "long",
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23",
    }).format(ms);
  } catch {
    return new Date(ms).toISOString().slice(0, 16).replace("T", " ");
  }
}

function hourIn(ms: number, tz: string): number {
  try {
    return Number(
      new Intl.DateTimeFormat("en-GB", { timeZone: tz, hour: "2-digit", hourCycle: "h23" }).format(ms),
    );
  } catch {
    return new Date(ms).getUTCHours();
  }
}

function isGitHub(url: string): boolean {
  try {
    const u = new URL(url);
    return u.protocol === "https:" && u.hostname === "github.com";
  } catch {
    return false;
  }
}

export function esc(s: string): string {
  return s.replace(
    /[&<>"']/g,
    (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!,
  );
}
