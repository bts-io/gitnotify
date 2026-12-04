import { type Digest, type DigestIncident, type DigestPr, isEmpty } from "../core/digest";
import { localLabel, nextOccurrence, parseTimes, validTimeZone } from "../core/schedule";
import { audit } from "../shared/audit";
import { type DueDigest, digestForRepos, queueScheduledDigests } from "../shared/digest";
import {
  builtInAddress,
  builtInEmail,
  explainRelay,
  loadRelay,
  newRelaySecret,
  postRelay,
  RELAY_REPO,
  relayUrlProblem,
  saveRelayTest,
  sendBuiltIn,
  sendEmailDigest,
} from "../shared/email";
import { code, colours, type DiscordMessage, md, message } from "./message";
import { label, plural, since } from "./render";
import { bot } from "./rest";
import { postWebhook, type SendResult, sendDm } from "./send";
import { ensureWebhook, isPrivate, overwrites } from "./setup";
import { personByDiscord, webhookUrl } from "./store";

/**
 * Digests in Discord (#3): a team digest in a private channel an admin picks, and personal digests by DM for people
 * who ask. The cron moves each due schedule on and queues one job per send; the job claims `digest:<id>:<slot>`
 * in `sends`, so a retry or an overlapping cron never sends twice. Core builds the content; this file draws it.
 */

const DAY = 24 * 60 * 60 * 1000;
const PER_SECTION = 8;

export type DigestJob = {
  type: "digest";
  id: number;
  /** The scheduled instant this send is for (UTC ms). */
  slot: number;
  deliveryId: string;
  event: string;
  repo: string;
};

type Row = DueDigest & {
  guild_id: string;
  kind: "team" | "person";
  discord_user_id: string;
  channel_id: string | null;
  via: "channel" | "dm" | "email" | "off";
  last_sent_at: number | null;
};

// ── Drawing ────────────────────────────────────────────────────────────────────────────────────────────────

export function renderDigest(d: Digest, opts: { tz: string; slot: number }): DiscordMessage {
  const counts = [
    d.open.length ? `🔴 ${d.open.length} broken` : "",
    d.reviews.length ? `👀 ${d.reviews.length} waiting for review` : "",
    d.changes.length ? `🔧 ${plural(d.changes.length, "PR")} with changes requested` : "",
    d.resolved.length ? `✅ ${d.resolved.length} fixed` : "",
  ].filter(Boolean);
  const sections = [
    section(d.reader ? "🔴 Broken, and yours to fix" : "🔴 Broken", d.open, (i) => incidentLine(i, d.at)),
    section(d.reader ? "👀 Waiting for your review" : "👀 Waiting for review", d.reviews, (p) =>
      prLine(p, d.at, d.reader ? "asked" : "waiting on"),
    ),
    section(d.reader ? "🔧 Your PRs with changes requested" : "🔧 Changes requested", d.changes, (p) =>
      prLine(p, d.at, "by"),
    ),
    section("✅ Fixed since the last digest", d.resolved, (i) => fixedLine(i)),
  ].filter((s): s is string => !!s);
  return message({
    accent: d.open.length
      ? colours.failure
      : d.reviews.length || d.changes.length
        ? colours.waiting
        : colours.success,
    heading: `📬 ${d.reader ? "Your GitNotify digest" : "GitNotify digest"} · ${localLabel(opts.slot, opts.tz)}`,
    lines: [counts.join(" · ")],
    sections,
    footer: `${opts.tz} · ${d.reader ? "`/digest me` changes it" : "`/digest channel` changes it"}`,
    buttons: [],
  });
}

function section<T>(title: string, items: T[], line: (t: T) => string): string | undefined {
  if (!items.length) return undefined;
  const shown = items.slice(0, PER_SECTION).map((t) => `• ${line(t)}`);
  const more = items.length - PER_SECTION;
  return [`**${title}**`, ...shown, ...(more > 0 ? [`-# … and ${more} more`] : [])].join("\n");
}

function incidentLine(i: DigestIncident, now: number): string {
  const owner = i.owner ? ` · owner ${md(i.owner)}` : "";
  const from = i.pr ? ` · from #${i.pr}` : "";
  return `${label(i)} in ${md(i.repo)}${owner} · broken ${since(i.openedAt, now)} · ${plural(i.failures, "failed run")}${from}`;
}

function fixedLine(i: DigestIncident): string {
  return `${label(i)} in ${md(i.repo)}${i.resolvedNumber ? ` · fixed by run #${i.resolvedNumber}` : ""}`;
}

function prLine(p: DigestPr, now: number, who: string): string {
  return `${md(p.repo)} #${p.number} ${md(p.title, 90)} · by ${md(p.author)} · ${who} ${p.people.map((l) => md(l)).join(", ")} · ${since(p.since, now)}`;
}

// ── Building one ───────────────────────────────────────────────────────────────────────────────────────────

/** A server's digest now, for its team or for one linked person. Only repositories routed there and not paused. */
export async function digestFor(
  env: Env,
  guildId: string,
  reader: string | undefined,
  sinceMs: number,
  now: number,
): Promise<Digest> {
  const { results } = await env.DB.prepare(
    "SELECT DISTINCT repo_id FROM discord_routes WHERE guild_id = ? AND paused = 0",
  )
    .bind(guildId)
    .all<{ repo_id: number }>();
  return digestForRepos(
    env.DB,
    results.map((r) => r.repo_id),
    reader,
    sinceMs,
    now,
  );
}

// ── The schedule ───────────────────────────────────────────────────────────────────────────────────────────

/** The cron (every 15 minutes): move each due schedule to its next slot, and queue a send for the slot it passed. */
export async function queueDueDigests(env: Env, now = Date.now()): Promise<number> {
  const { results } = await env.DB.prepare(
    "SELECT * FROM discord_digests WHERE via != 'off' AND next_at <= ? ORDER BY next_at LIMIT 200",
  )
    .bind(now)
    .all<Row>();
  return queueScheduledDigests(
    results,
    async (row, next) => {
      const moved = await env.DB.prepare(
        "UPDATE discord_digests SET next_at = ? WHERE id = ? AND next_at = ?",
      )
        .bind(next, row.id, row.next_at)
        .run();
      return !!moved.meta.changes;
    },
    async (row) => {
      const job: DigestJob = {
        type: "digest",
        id: row.id,
        slot: row.next_at!,
        deliveryId: `digest:${row.id}:${row.next_at}`,
        event: "digest",
        repo: "-",
      };
      await env.NOTIFY.send(job, { contentType: "json" });
    },
    now,
  );
}

/** One scheduled send. Empty digests are skipped (and count as sent: nothing happened since). */
export async function deliverDigest(env: Env, job: DigestJob, now = Date.now()): Promise<SendResult> {
  const log = { msg: "digest", digest: job.id, slot: job.slot };
  const row = await env.DB.prepare("SELECT * FROM discord_digests WHERE id = ?").bind(job.id).first<Row>();
  if (!row || row.via === "off") return { outcome: "drop", status: 0, reason: "no-digest" };
  const target = row.kind === "team" ? `channel:${row.channel_id}` : `${row.via}:${row.discord_user_id}`;
  if (
    await env.DB.prepare("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
      .bind(job.deliveryId, target)
      .first()
  ) {
    console.log({ ...log, outcome: "already-sent" });
    return { outcome: "sent", status: 0 };
  }
  const guild = await env.DB.prepare("SELECT status FROM discord_guilds WHERE guild_id = ?")
    .bind(row.guild_id)
    .first<{ status: string }>();
  if (guild?.status === "removed") return { outcome: "drop", status: 0, reason: "guild-removed" };

  let reader: string | undefined;
  if (row.kind === "person") {
    const person = await personByDiscord(env.DB, row.guild_id, row.discord_user_id);
    if (!person) {
      // Unlinked (or /forget-me): their digest goes with them.
      await env.DB.prepare("DELETE FROM discord_digests WHERE id = ?").bind(row.id).run();
      return { outcome: "drop", status: 0, reason: "not-linked" };
    }
    reader = person.githubLogin;
  }
  const digest = await digestFor(env, row.guild_id, reader, row.last_sent_at ?? job.slot - DAY, job.slot);
  let result: SendResult = { outcome: "sent", status: 0 };
  if (isEmpty(digest)) console.log({ ...log, guild: row.guild_id, kind: row.kind, outcome: "empty" });
  else {
    const body = renderDigest(digest, { tz: row.tz, slot: job.slot });
    if (row.kind === "team") {
      let url = await webhookUrl(env.DB, env.GITNOTIFY_MASTER_KEY, row.guild_id, row.channel_id!);
      if (!url) {
        await ensureWebhook(env, row.guild_id, row.channel_id!);
        url = await webhookUrl(env.DB, env.GITNOTIFY_MASTER_KEY, row.guild_id, row.channel_id!);
      }
      result = url
        ? (await postWebhook(url, body)).result
        : { outcome: "drop", status: 0, reason: "no-webhook" };
    } else if (row.via === "email")
      result = await sendEmailDigest(
        env,
        { table: "discord_email_relays", column: "guild_id", id: row.guild_id },
        job.deliveryId,
        {
          version: 1,
          platform: "discord",
          kind: "digest",
          reader: reader!,
          tz: row.tz,
          slot: job.slot,
          digest,
        },
      );
    else result = await sendDm(env.DISCORD_BOT_TOKEN, row.discord_user_id, body);
    console.log({
      ...log,
      guild: row.guild_id,
      kind: row.kind,
      outcome: result.outcome,
      status: result.status,
    });
  }
  if (result.outcome === "retry") return result;
  await env.DB.batch([
    env.DB.prepare(
      "INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
    ).bind(job.deliveryId, target, now),
    env.DB.prepare("UPDATE discord_digests SET last_sent_at = ? WHERE id = ?").bind(job.slot, row.id),
  ]);
  return result;
}

// ── Commands ───────────────────────────────────────────────────────────────────────────────────────────────

type Options = { name?: string; value?: string | boolean }[];
const option = (options: Options | undefined, name: string) =>
  options?.find((o) => o.name === name)?.value as string | undefined;

/** Saves a schedule and says when it's next. */
async function save(
  env: Env,
  s: {
    guildId: string;
    kind: "team" | "person";
    userId: string;
    channelId?: string;
    via: string;
    tz: string;
    times: string[];
  },
  now: number,
): Promise<number> {
  const next = nextOccurrence(now, s.tz, s.times);
  await env.DB.prepare(
    `INSERT INTO discord_digests (guild_id, kind, discord_user_id, channel_id, via, tz, times, next_at, created_at, updated_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
     ON CONFLICT (guild_id, kind, discord_user_id) DO UPDATE SET channel_id = excluded.channel_id, via = excluded.via,
       tz = excluded.tz, times = excluded.times, next_at = excluded.next_at, updated_at = excluded.updated_at`,
  )
    .bind(
      s.guildId,
      s.kind,
      s.kind === "team" ? "" : s.userId,
      s.channelId ?? null,
      s.via,
      s.tz,
      JSON.stringify(s.times),
      next,
      now,
      now,
    )
    .run();
  return next;
}

function when(tz: string, times: string[], next: number): string {
  return `at ${times.join(" and ")} (${tz}). Next: ${localLabel(next, tz)}, <t:${Math.floor(next / 1000)}:R>. Skipped when there's nothing to say.`;
}

/**
 * `/digest channel | me | off | preview`. Replies are private. Returns a message body; the caller wraps it.
 * `manage` is whether the member may manage the server.
 */
export async function digestCommand(
  env: Env,
  i: { guildId: string; userId: string; manage: boolean; sub?: string; options?: Options },
  now = Date.now(),
): Promise<DiscordMessage> {
  const say = (heading: string, lines: string[], accent: number = colours.neutral) =>
    message({ accent, heading, lines, buttons: [] });
  const tz = option(i.options, "timezone")?.trim() ?? "";
  const times = parseTimes(option(i.options, "times") ?? "09:00");
  const badTime = () =>
    !validTimeZone(tz)
      ? say("Digest", [
          `${code(tz || "?")} isn't a time zone. Pick one from the list, e.g. ${code("Europe/Berlin")}.`,
        ])
      : !times
        ? say("Digest", ["Times look like `09:00` or `09:00, 21:00` (up to 4, 24-hour clock)."])
        : undefined;

  if (i.sub === "channel") {
    if (!i.manage) return say("Digest", ["The team digest needs the **Manage Server** permission."]);
    const bad = badTime();
    if (bad) return bad;
    let channelId = option(i.options, "channel") ?? "";
    if (!channelId) {
      // No channel picked: GitNotify makes its own private one (or reuses the one it made before).
      const made = await digestChannel(env, i.guildId);
      if ("problem" in made) return say("Digest", [made.problem]);
      channelId = made.id;
    } else {
      // The team digest shows every followed repository's activity: only a private channel may receive it.
      const ch = /^\d{5,20}$/.test(channelId) ? await bot(env, "GET", `/channels/${channelId}`) : undefined;
      if (ch?.status === 403)
        return say("Digest", [
          `GitNotify can't see <#${channelId}>: it's private and GitNotify isn't in it. Either add GitNotify to that channel (View Channel, Send Messages, Manage Webhooks), or run \`/digest channel\` **without** a channel and GitNotify makes its own private one.`,
        ]);
      if (!ch?.ok || ch.data?.guild_id !== i.guildId || ch.data?.type !== 0)
        return say("Digest", ["That isn't a text channel in this server."]);
      if (!isPrivate(ch.data, i.guildId))
        return say("Digest", [
          "That channel is visible to everyone, and the digest includes private repositories' activity. Pick a private channel, or leave `channel` empty and GitNotify makes a private one.",
        ]);
    }
    try {
      await ensureWebhook(env, i.guildId, channelId);
    } catch (e) {
      return say("Digest", [
        `GitNotify couldn't set up posting there: ${md(String((e as Error).message), 200)}`,
      ]);
    }
    const next = await save(env, { ...i, kind: "team", channelId, via: "channel", tz, times: times! }, now);
    await audit(env.DB, `discord:${i.userId}`, "digest.team", `${i.guildId}:${channelId}`);
    return say("Team digest on", [`In <#${channelId}>, ${when(tz, times!, next)}`], colours.success);
  }

  if (i.sub === "me") {
    const person = await personByDiscord(env.DB, i.guildId, i.userId);
    if (!person)
      return say("Digest", ["Link your GitHub account first with `/link`: your digest is about your work."]);
    const bad = badTime();
    if (bad) return bad;
    const via = option(i.options, "via") === "email" ? "email" : "dm";
    if (via === "email" && builtInEmail(env, i.guildId)) {
      if (!builtInAddress(env, person.githubLogin))
        return say("Digest", [
          `GitNotify has no email address for ${md(person.githubLogin)}. Ask whoever runs this GitNotify to add you; until then, choose DM.`,
        ]);
      // A test first, so a wrong address shows up now rather than at the next digest.
      const test = await sendBuiltIn(env, {
        version: 1,
        platform: "discord",
        kind: "test",
        reader: person.githubLogin,
        tz,
        slot: now,
      });
      if (test.outcome !== "sent")
        return say(
          "Digest",
          ["The test email didn't go out. Try again in a minute, or choose DM."],
          colours.failure,
        );
    } else if (
      via === "email" &&
      (await loadRelay(env, { table: "discord_email_relays", column: "guild_id", id: i.guildId }))?.status !==
        "active"
    )
      return say("Digest", [
        "This server has no working email relay yet. An admin sets one up with `/digest email`; until then, choose DM.",
      ]);
    const next = await save(env, { ...i, kind: "person", via, tz, times: times! }, now);
    await audit(env.DB, `discord:${i.userId}`, "digest.person", `${i.guildId}:${via}`);
    return say(
      "Your digest is on",
      [
        `${via === "email" ? "By email, through this server's relay (to the address it has for your GitHub login)" : "By DM"}, ${when(tz, times!, next)}`,
        "-# It holds only what involves you: incidents you own, reviews asked of you, your PRs with changes requested.",
      ],
      colours.success,
    );
  }

  if (i.sub === "email") {
    if (!i.manage) return say("Digest", ["Email digests are set up by someone with **Manage Server**."]);
    if (builtInEmail(env, i.guildId))
      return say("Digest", [
        "This server uses GitNotify's own email: no relay needed. People turn it on with `/digest me via: email`.",
      ]);
    const url = option(i.options, "url")?.trim();
    if (!url) {
      const secret = await newRelaySecret(
        env,
        { table: "discord_email_relays", column: "guild_id", id: i.guildId },
        now,
      );
      await audit(env.DB, `discord:${i.userId}`, "digest.email.secret", i.guildId);
      return message({
        accent: colours.waiting,
        heading: "Email digests: your own relay",
        lines: [
          "GitNotify doesn't send email itself: a small relay Worker in **your** Cloudflare account sends from **your** domain, only to the addresses **you** list.",
          "",
          "**1.** Deploy the relay (steps in its README). **2.** Set its `GITNOTIFY_SECRET` to this, shown only once:",
          `\`\`\`\n${secret}\n\`\`\``,
          "**3.** Run `/digest email url:` with the relay's address. GitNotify sends you a signed test email.",
          "-# A new secret replaces the old one: an existing relay stops until it has the new secret and passes the test.",
        ],
        buttons: [{ label: "The relay and its README", url: RELAY_REPO }],
      });
    }
    const problem = relayUrlProblem(url);
    if (problem) return say("Digest", [problem]);
    const relay = await loadRelay(env, { table: "discord_email_relays", column: "guild_id", id: i.guildId });
    if (!relay)
      return say("Digest", ["Run `/digest email` without a URL first: it gives you the relay's secret."]);
    const person = await personByDiscord(env.DB, i.guildId, i.userId);
    if (!person)
      return say("Digest", [
        "Link your GitHub account with `/link` first: the test email goes to your address on the relay.",
      ]);
    const r = await postRelay(
      url,
      relay.secret,
      `test:${i.guildId}:${now}`,
      {
        version: 1,
        platform: "discord",
        kind: "test",
        reader: person.githubLogin,
        tz: "UTC",
        slot: now,
      },
      2500,
    );
    const ok = r.status === 202;
    await saveRelayTest(
      env,
      { table: "discord_email_relays", column: "guild_id", id: i.guildId },
      url,
      ok,
      now,
    );
    await audit(env.DB, `discord:${i.userId}`, ok ? "digest.email.on" : "digest.email.failed", i.guildId);
    return ok
      ? say(
          "Email digests on",
          [
            "The relay answered and sent you a test email. People can now choose email with `/digest me via: email`.",
          ],
          colours.success,
        )
      : say(
          "Email relay didn't work",
          [`The test failed: ${md(explainRelay(r), 300)}.`, "Fix that and run this again."],
          colours.failure,
        );
  }

  if (i.sub === "off") {
    const which = option(i.options, "which");
    if ((which === "team" || which === "email") && !i.manage)
      return say("Digest", ["That needs the **Manage Server** permission."]);
    if (which === "email") {
      await env.DB.prepare("DELETE FROM discord_email_relays WHERE guild_id = ?").bind(i.guildId).run();
      const moved = await env.DB.prepare(
        "UPDATE discord_digests SET via = 'dm', updated_at = ? WHERE guild_id = ? AND via = 'email'",
      )
        .bind(now, i.guildId)
        .run();
      await audit(env.DB, `discord:${i.userId}`, "digest.email.off", i.guildId);
      return say("Digest", [
        `Email is off for this server and its secret is forgotten.${moved.meta.changes ? ` ${plural(moved.meta.changes, "person's digest")} moved to DM.` : ""}`,
      ]);
    }
    const r = await env.DB.prepare(
      "UPDATE discord_digests SET via = 'off', updated_at = ? WHERE guild_id = ? AND kind = ? AND discord_user_id = ?",
    )
      .bind(now, i.guildId, which === "team" ? "team" : "person", which === "team" ? "" : i.userId)
      .run();
    return say("Digest", [
      r.meta.changes ? "Off. Turn it on again any time." : "There was no digest to turn off.",
    ]);
  }

  if (i.sub === "preview") {
    const person = await personByDiscord(env.DB, i.guildId, i.userId);
    if (!person && !i.manage)
      return say("Digest", ["Link your GitHub account first with `/link`: your digest is about your work."]);
    const d = await digestFor(env, i.guildId, person?.githubLogin, now - DAY, now);
    if (isEmpty(d))
      return say("Digest", [
        person
          ? "Nothing involves you right now, so your digest would be skipped."
          : "Nothing to report right now.",
      ]);
    // Shown in the zone the reader's (or the team's) digest uses, if one is set.
    const saved = await env.DB.prepare(
      "SELECT tz FROM discord_digests WHERE guild_id = ? AND kind = ? AND discord_user_id = ?",
    )
      .bind(i.guildId, person ? "person" : "team", person ? i.userId : "")
      .first<{ tz: string }>();
    return renderDigest(d, { tz: saved?.tz ?? "UTC", slot: now });
  }
  return say("Digest", ["That isn't a digest command."]);
}

/**
 * GitNotify's own private #gitnotify-digest: the one it made before if it still exists, else a new one readable by the
 * same roles as the channels /setup built (admins always see it).
 */
async function digestChannel(env: Env, guildId: string): Promise<{ id: string } | { problem: string }> {
  const before = await env.DB.prepare(
    "SELECT channel_id FROM discord_digests WHERE guild_id = ? AND kind = 'team' AND channel_id IS NOT NULL",
  )
    .bind(guildId)
    .first<{ channel_id: string }>();
  if (before) {
    const ch = await bot(env, "GET", `/channels/${before.channel_id}`);
    if (ch.ok && ch.data?.name === "gitnotify-digest") return { id: before.channel_id };
  }
  const { results } = await env.DB.prepare("SELECT roles FROM discord_layouts WHERE guild_id = ?")
    .bind(guildId)
    .all<{ roles: string }>();
  const roles = [...new Set(results.flatMap((r) => JSON.parse(r.roles) as string[]))];
  const r = await bot(env, "POST", `/guilds/${guildId}/channels`, {
    name: "gitnotify-digest",
    type: 0,
    topic: "GitNotify: the team digest of what needs attention",
    permission_overwrites: overwrites(guildId, env.DISCORD_APPLICATION_ID, roles),
  });
  if (!r.ok || typeof r.data?.id !== "string")
    return {
      problem:
        r.status === 403
          ? "GitNotify needs **Manage Channels** to make its digest channel. Re-invite it with the setup permissions, or pick a private channel it's in."
          : `Discord answered ${r.status} while creating the digest channel.`,
    };
  return { id: r.data.id };
}

/** Time-zone suggestions for the `timezone` option, from the runtime's own list. */
export function timeZones(query: string): { name: string; value: string }[] {
  let all: string[];
  try {
    all = (Intl as unknown as { supportedValuesOf(k: string): string[] }).supportedValuesOf("timeZone");
  } catch {
    all = ["UTC", "Europe/Berlin", "Europe/London", "America/New_York", "Asia/Tokyo"];
  }
  const q = query.trim().toLowerCase().replace(/\s+/g, "_");
  return ["UTC", ...all.filter((z) => z !== "UTC")]
    .filter((z) => !q || z.toLowerCase().includes(q))
    .slice(0, 25)
    .map((z) => ({ name: z, value: z }));
}
