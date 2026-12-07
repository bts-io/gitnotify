// Notices for the operator: a card when an account installs or removes the GitHub App, or a Discord server, Slack
// workspace or Telegram group adds or removes GitNotify, and a daily digest of usage. They go to one private channel
// through the webhook in OPS_WEBHOOK_URL; with it unset nothing is sent and nothing is read.
//
// Lifecycle notices come from the audit trail every platform already writes: the 15 minute trigger reads the rows
// added since the last run (a cursor in ops_state), so no request path waits on the operator channel.

import { type Card, colours, md, message } from "./discord/message";
import { bot } from "./discord/rest";
import { postWebhook } from "./discord/send";

const DAY = 24 * 60 * 60 * 1000;
const SITE = "https://gitnotify.app";
const PUBLIC_REPO = "bts-io/gitnotify";
/** Cards per run; a burst beyond it is summed up in one card instead of flooding the channel. */
const MAX_NOTICES = 10;

const num = (n: number) => n.toLocaleString("en-US");
const stamp = (now: number) => `<t:${Math.floor(now / 1000)}:f>`;

async function post(env: Env, kind: string, card: Card): Promise<boolean> {
  if (!env.OPS_WEBHOOK_URL) return false;
  try {
    const { result } = await postWebhook(env.OPS_WEBHOOK_URL, message(card));
    console.log({ msg: "ops", kind, outcome: result.outcome, status: result.status });
    return result.outcome === "sent";
  } catch (e) {
    console.error({ msg: "ops", kind, outcome: "error", error: String(e) });
    return false;
  }
}

type Row = { id: number; at: number; action: string; subject: string };

/** Audit actions that become a card: what it says, and whether it is a gain or a loss. */
const NOTICES: Record<string, { platform: Platform; verb: "added" | "back" | "removed" | "paused" }> = {
  "install.created": { platform: "github", verb: "added" },
  "install.unsuspended": { platform: "github", verb: "back" },
  "install.suspended": { platform: "github", verb: "paused" },
  "install.deleted": { platform: "github", verb: "removed" },
  "guild.installed": { platform: "discord", verb: "added" },
  "guild.removed": { platform: "discord", verb: "removed" },
  "workspace.installed": { platform: "slack", verb: "added" },
  "workspace.removed": { platform: "slack", verb: "removed" },
  "group.added": { platform: "telegram", verb: "added" },
  "group.removed": { platform: "telegram", verb: "removed" },
};

type Platform = "github" | "discord" | "slack" | "telegram";

const LABEL: Record<Platform, { one: string; many: string }> = {
  github: { one: "GitHub account", many: "GitHub installs" },
  discord: { one: "Discord server", many: "Discord servers" },
  slack: { one: "Slack workspace", many: "Slack workspaces" },
  telegram: { one: "Telegram group", many: "Telegram groups" },
};

const one = async (db: D1Database, sql: string, ...args: unknown[]) =>
  (
    await db
      .prepare(sql)
      .bind(...args)
      .first<{ n: number | null }>()
  )?.n ?? 0;

async function totals(db: D1Database): Promise<Record<Platform, number>> {
  return {
    github: await one(db, "SELECT COUNT(*) AS n FROM installations WHERE status = 'active'"),
    discord: await one(db, "SELECT COUNT(*) AS n FROM discord_guilds WHERE status = 'active'"),
    slack: await one(db, "SELECT COUNT(*) AS n FROM slack_workspaces WHERE status = 'active'"),
    telegram: await one(db, "SELECT COUNT(*) AS n FROM telegram_groups WHERE status = 'active'"),
  };
}

/** The name the operator knows the account or space by, and a line of detail. */
async function describe(
  env: Env,
  platform: Platform,
  subject: string,
): Promise<{ name?: string; detail?: string }> {
  const db = env.DB;
  if (platform === "github") {
    const [id, repos] = subject.split(":");
    const r = await db
      .prepare("SELECT account_login AS name FROM installations WHERE installation_id = ?")
      .bind(Number(id))
      .first<{ name: string | null }>();
    const detail =
      repos === "all" ? "all repositories" : repos ? `${num(Number(repos))} repositories` : undefined;
    return { name: r?.name ?? undefined, detail };
  }
  if (platform === "discord") {
    try {
      const g = await bot(env, "GET", `/guilds/${subject}?with_counts=true`);
      if (g.ok) {
        const members = g.data?.approximate_member_count;
        return {
          name: typeof g.data?.name === "string" ? g.data.name : undefined,
          detail: typeof members === "number" ? `${num(members)} members` : undefined,
        };
      }
    } catch {
      // Discord asked to slow down, or the bot already left: the card goes out without the name.
    }
    return {};
  }
  if (platform === "slack") {
    const r = await db
      .prepare("SELECT team_name AS name FROM slack_workspaces WHERE team_id = ?")
      .bind(subject)
      .first<{ name: string | null }>();
    return { name: r?.name ?? undefined };
  }
  const r = await db
    .prepare("SELECT title AS name FROM telegram_groups WHERE chat_id = ?")
    .bind(Number(subject))
    .first<{ name: string | null }>();
  return { name: r?.name ?? undefined };
}

export async function noticeCard(env: Env, row: Row, total: number): Promise<Card | undefined> {
  const n = NOTICES[row.action];
  if (!n) return undefined;
  const { name, detail } = await describe(env, n.platform, row.subject);
  const label = LABEL[n.platform];
  const who = name ? md(name, 100) : `a ${label.one}`;
  const heading = {
    added: `🟢 ${label.one} added: ${who}`,
    back: `🟢 ${label.one} back: ${who}`,
    removed: `🔴 ${label.one} removed: ${who}`,
    paused: `🟡 ${label.one} suspended: ${who}`,
  }[n.verb];
  return {
    accent: n.verb === "removed" ? colours.failure : n.verb === "paused" ? colours.waiting : colours.success,
    heading,
    lines: [
      [detail, `${num(total)} ${label.many.toLowerCase()} now`].filter(Boolean).join(" · "),
      `**Id** · \`${md(row.subject.split(":")[0], 40)}\``,
    ],
    footer: `GitNotify · installs · ${stamp(row.at)}`,
    buttons: [],
  };
}

/** Posts a card for every lifecycle row added to the audit trail since the last run. */
export async function notices(env: Env, now = Date.now()): Promise<number> {
  if (!env.OPS_WEBHOOK_URL) return 0;
  const db = env.DB;
  const cursor = await db
    .prepare("SELECT value FROM ops_state WHERE key = 'audit'")
    .first<{ value: number }>();
  if (!cursor) {
    // First run: start from now, so years of history are not replayed into the channel.
    const last = await one(db, "SELECT MAX(id) AS n FROM audit");
    await db.prepare("INSERT INTO ops_state (key, value) VALUES ('audit', ?)").bind(last).run();
    return 0;
  }
  const actions = Object.keys(NOTICES);
  const { results } = await db
    .prepare(
      `SELECT id, at, action, subject FROM audit WHERE id > ? AND action IN (${actions.map(() => "?").join(",")})
       ORDER BY id LIMIT 200`,
    )
    .bind(cursor.value, ...actions)
    .all<Row>();
  const newest = await one(db, "SELECT MAX(id) AS n FROM audit");
  if (results.length === 0) {
    if (newest > cursor.value) await advance(db, newest);
    return 0;
  }
  const total = await totals(db);
  let sent = 0;
  for (const row of results.slice(0, MAX_NOTICES)) {
    const card = await noticeCard(env, row, total[NOTICES[row.action]?.platform ?? "github"]);
    if (card && (await post(env, "notice", card))) sent++;
  }
  if (results.length > MAX_NOTICES) {
    const rest = results.slice(MAX_NOTICES);
    const count = new Map<string, number>();
    for (const r of rest) count.set(r.action, (count.get(r.action) ?? 0) + 1);
    await post(env, "notice-burst", {
      accent: colours.waiting,
      heading: `🟡 ${num(rest.length)} more install changes`,
      lines: [...count].map(([action, n]) => `**${md(action, 40)}** · ${num(n)}`),
      footer: `GitNotify · installs · ${stamp(now)}`,
      buttons: [],
    });
  }
  // Rows beyond the 200 read here are counted in the next digest, not carded.
  await advance(db, results.length === 200 ? (results.at(-1)?.id ?? newest) : newest);
  return sent;
}

const advance = (db: D1Database, id: number) =>
  db.prepare("UPDATE ops_state SET value = ? WHERE key = 'audit'").bind(id).run();

export type Digest = {
  totals: Record<Platform, number>;
  added: Record<Platform, number>;
  removed: Record<Platform, number>;
  repos: number;
  routed: number;
  deliveries: number;
  sent: number;
  merges: number;
  opened: number;
  open: number;
  github?: { stars: number; forks: number; downloads: number; release?: string };
};

const ADDED: Record<Platform, string[]> = {
  github: ["install.created", "install.unsuspended"],
  discord: ["guild.installed"],
  slack: ["workspace.installed"],
  telegram: ["group.added"],
};
const REMOVED: Record<Platform, string[]> = {
  github: ["install.deleted", "install.suspended"],
  discord: ["guild.removed"],
  slack: ["workspace.removed"],
  telegram: ["group.removed"],
};

async function changes(db: D1Database, map: Record<Platform, string[]>, since: number) {
  const out = {} as Record<Platform, number>;
  for (const [p, actions] of Object.entries(map) as [Platform, string[]][])
    out[p] = await one(
      db,
      `SELECT COUNT(*) AS n FROM audit WHERE at >= ? AND action IN (${actions.map(() => "?").join(",")})`,
      since,
      ...actions,
    );
  return out;
}

/** Stars, forks and release downloads of the public repository; best effort, left out when GitHub refuses. */
export async function publicRepo(): Promise<Digest["github"]> {
  const get = (path: string) =>
    fetch(`https://api.github.com/repos/${PUBLIC_REPO}${path}`, {
      headers: { accept: "application/vnd.github+json", "user-agent": "GitNotify-ops" },
    });
  try {
    const [repo, releases] = await Promise.all([get(""), get("/releases?per_page=100")]);
    if (!repo.ok || !releases.ok) return undefined;
    const r = (await repo.json()) as { stargazers_count?: number; forks_count?: number };
    const rel = (await releases.json()) as { tag_name?: string; assets?: { download_count?: number }[] }[];
    return {
      stars: r.stargazers_count ?? 0,
      forks: r.forks_count ?? 0,
      downloads: rel.reduce(
        (s, x) => s + (x.assets ?? []).reduce((a, b) => a + (b.download_count ?? 0), 0),
        0,
      ),
      release: rel[0]?.tag_name,
    };
  } catch {
    return undefined;
  }
}

export async function digestFigures(db: D1Database, now = Date.now()): Promise<Digest> {
  const since = now - DAY;
  return {
    totals: await totals(db),
    added: await changes(db, ADDED, since),
    removed: await changes(db, REMOVED, since),
    repos: await one(db, "SELECT COUNT(*) AS n FROM repos"),
    routed: await one(
      db,
      `SELECT COUNT(*) AS n FROM (SELECT repo_id FROM discord_guild_repos UNION SELECT repo_id FROM slack_workspace_repos
       UNION SELECT repo_id FROM telegram_group_repos)`,
    ),
    deliveries: await one(db, "SELECT COUNT(*) AS n FROM deliveries WHERE received_at >= ?", since),
    sent: await one(db, "SELECT COUNT(*) AS n FROM sends WHERE sent_at >= ?", since),
    merges: await one(db, "SELECT COUNT(*) AS n FROM merges WHERE merged_at >= ?", since),
    opened: await one(db, "SELECT COUNT(*) AS n FROM incidents WHERE opened_at >= ?", since),
    open: await one(db, "SELECT COUNT(*) AS n FROM incidents WHERE status != 'resolved'"),
  };
}

export function digestCard(d: Digest, now = Date.now()): Card {
  const change = (p: Platform) => {
    const parts = [d.added[p] ? `+${num(d.added[p])}` : "", d.removed[p] ? `−${num(d.removed[p])}` : ""];
    const s = parts.filter(Boolean).join(" ");
    return s ? ` (${s} in 24 h)` : "";
  };
  const lost = Object.values(d.removed).reduce((a, b) => a + b, 0);
  const gained = Object.values(d.added).reduce((a, b) => a + b, 0);
  const sections = d.github
    ? [
        [
          `**Public repository** · ${num(d.github.stars)} stars · ${num(d.github.forks)} forks`,
          `**Self-hosted downloads** · ${num(d.github.downloads)} across releases${d.github.release ? ` · latest ${md(d.github.release, 30)}` : ""}`,
        ].join("\n"),
      ]
    : [];
  return {
    // Amber on a day that lost more than it gained, so a glance says whether to look.
    accent: lost > gained ? colours.waiting : colours.success,
    heading: "📬 Daily digest",
    lines: [
      `**${num(d.sent)} cards sent** in the last 24 hours, from ${num(d.deliveries)} GitHub deliveries`,
      `**GitHub installs** · ${num(d.totals.github)}${change("github")}`,
      `**Discord** · ${num(d.totals.discord)}${change("discord")} · **Slack** · ${num(d.totals.slack)}${change("slack")} · **Telegram** · ${num(d.totals.telegram)}${change("telegram")}`,
      `**Repositories** · ${num(d.routed)} connected of ${num(d.repos)} seen`,
      `**Merges** · ${num(d.merges)} · **Incidents** · ${num(d.opened)} opened, ${num(d.open)} open`,
    ],
    sections,
    footer: `GitNotify · daily digest · ${stamp(now)}`,
    buttons: [{ label: "Open gitnotify.app", url: SITE }],
  };
}

export async function digest(env: Env, now = Date.now()) {
  if (!env.OPS_WEBHOOK_URL) return;
  const d = await digestFigures(env.DB, now);
  d.github = await publicRepo();
  await post(env, "digest", digestCard(d, now));
}
