import { type Digest, type DigestIncident, type DigestPr, isEmpty } from "../core/digest";
import { localLabel, nextOccurrence } from "../core/schedule";
import { audit } from "../shared/audit";
import {
  canonicalZone,
  type DigestArgs,
  type DueDigest,
  digestForRepos,
  queueScheduledDigests,
  parseDigestArgs as sharedParseDigestArgs,
} from "../shared/digest";

export { canonicalZone } from "../shared/digest";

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
import { channelStatus, RetryLater, slackApi } from "./api";
import type { SlackMessage } from "./blocks";
import { COLOURS, card, code, when } from "./blocks";
import type { SlackSendResult } from "./deliver";
import { mayManage } from "./gate";
import { NAME_ATTEMPTS } from "./names";
import { slackPersonByUser } from "./people";
import { label, plural, since } from "./render";
import { workspaceByTeam, workspaceToken } from "./store";
import { mrkdwn } from "./text";

const DAY = 24 * 60 * 60 * 1000;
const PER_SECTION = 8;
type Row = DueDigest & {
  team_id: string;
  kind: "team" | "person";
  slack_user_id: string;
  channel_id: string | null;
  via: "channel" | "dm" | "email" | "off";
  last_sent_at: number | null;
};

/**
 * Digests in Slack (S6 of #6), as Discord's (#3): a team digest in GitNotify's own private channel, and personal
 * digests by DM or email for people linked in the workspace. The cron moves each due schedule on and queues one job
 * per send. The job claims `slack-digest:<id>:<slot>` in `sends`, so a retry or an overlapping cron never sends twice.
 * Contract: S6 of #6.
 */

export type SlackDigestJob = {
  type: "slack-digest";
  id: number;
  /** The scheduled instant this send is for (UTC ms). */
  slot: number;
  deliveryId: string;
  event: string;
  repo: string;
};

/** What `/gitnotify digest …` answers: mrkdwn text, and the digest itself for a preview. */
export type SlackReply = { text: string; attachments?: SlackMessage["attachments"] };

export type SlackDigestArgs = DigestArgs;

export function parseDigestArgs(args: string[]): SlackDigestArgs {
  const parsed = sharedParseDigestArgs(args);
  return { ...parsed, ...(parsed.url ? { url: parsed.url.replace(/^<|>$/g, "").split("|")[0] } : {}) };
}

export function renderSlackDigest(d: Digest, opts: { tz: string; slot: number }): SlackMessage {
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
  return card({
    color: d.open.length
      ? COLOURS.failure
      : d.reviews.length || d.changes.length
        ? COLOURS.waiting
        : COLOURS.success,
    heading: `📬 ${d.reader ? "Your GitNotify digest" : "GitNotify digest"} · ${localLabel(opts.slot, opts.tz)}`,
    lines: [counts.join(" · ")],
    sections,
    footer: `${mrkdwn(opts.tz)} · ${d.reader ? "`/gitnotify digest me` changes it" : "`/gitnotify digest team` changes it"}`,
    buttons: [],
  });
}

function section<T>(title: string, items: T[], line: (t: T) => string): string | undefined {
  if (!items.length) return undefined;
  const shown = items.slice(0, PER_SECTION).map((t) => `• ${line(t)}`);
  const more = items.length - PER_SECTION;
  return [`*${title}*`, ...shown, ...(more > 0 ? [`_… and ${more} more_`] : [])].join("\n");
}

function incidentLine(i: DigestIncident, now: number): string {
  const owner = i.owner ? ` · owner ${mrkdwn(i.owner)}` : "";
  const from = i.pr ? ` · from #${i.pr}` : "";
  return `${label(i)} in ${mrkdwn(i.repo)}${owner} · broken ${since(i.openedAt, now)} · ${plural(i.failures, "failed run")}${from}`;
}

function fixedLine(i: DigestIncident): string {
  return `${label(i)} in ${mrkdwn(i.repo)}${i.resolvedNumber ? ` · fixed by run #${i.resolvedNumber}` : ""}`;
}

function prLine(p: DigestPr, now: number, who: string): string {
  return `${mrkdwn(p.repo)} #${p.number} ${mrkdwn(p.title, 90)} · by ${mrkdwn(p.author)} · ${who} ${p.people.map((l) => mrkdwn(l)).join(", ")} · ${since(p.since, now)}`;
}

/** A workspace's digest now, for its team or one linked person: only repositories routed there and not paused. */
export async function slackDigestFor(
  env: Env,
  teamId: string,
  reader: string | undefined,
  sinceMs: number,
  now: number,
): Promise<Digest> {
  const { results } = await env.DB.prepare(
    "SELECT DISTINCT repo_id FROM slack_routes WHERE team_id = ? AND paused = 0",
  )
    .bind(teamId)
    .all<{ repo_id: number }>();
  return digestForRepos(
    env.DB,
    results.map((r) => r.repo_id),
    reader,
    sinceMs,
    now,
  );
}

/** The cron (every 15 minutes): move each due schedule to its next slot, and queue a send for the slot it passed. */
export async function queueDueSlackDigests(env: Env, now = Date.now()): Promise<number> {
  const { results } = await env.DB.prepare(
    "SELECT * FROM slack_digests WHERE via != 'off' AND next_at <= ? ORDER BY next_at LIMIT 200",
  )
    .bind(now)
    .all<Row>();
  return queueScheduledDigests(
    results,
    async (row, next) => {
      const moved = await env.DB.prepare("UPDATE slack_digests SET next_at = ? WHERE id = ? AND next_at = ?")
        .bind(next, row.id, row.next_at)
        .run();
      return !!moved.meta.changes;
    },
    async (row) => {
      const job: SlackDigestJob = {
        type: "slack-digest",
        id: row.id,
        slot: row.next_at!,
        deliveryId: `slack-digest:${row.id}:${row.next_at}`,
        event: "digest",
        repo: "-",
      };
      await env.NOTIFY.send(job, { contentType: "json" });
    },
    now,
  );
}

/** Deliver one slot and claim it after any permanent outcome, as Discord does. */
export async function deliverSlackDigest(
  env: Env,
  job: SlackDigestJob,
  now = Date.now(),
): Promise<SlackSendResult> {
  const log = { msg: "slack-digest", digest: job.id, slot: job.slot };
  const row = await env.DB.prepare("SELECT * FROM slack_digests WHERE id = ?").bind(job.id).first<Row>();
  if (!row || row.via === "off") return { outcome: "drop", status: 0, reason: "no-digest" };
  const target =
    row.kind === "team"
      ? `slack-channel:${row.team_id}:${row.channel_id}`
      : `slack-${row.via}:${row.team_id}:${row.slack_user_id}`;
  if (
    await env.DB.prepare("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
      .bind(job.deliveryId, target)
      .first()
  ) {
    console.log({ ...log, outcome: "already-sent" });
    return { outcome: "sent", status: 0 };
  }
  if ((await workspaceByTeam(env.DB, row.team_id))?.status !== "active")
    return { outcome: "drop", status: 0, reason: "workspace-removed" };
  let reader: string | undefined;
  if (row.kind === "person") {
    const person = await slackPersonByUser(env.DB, row.team_id, row.slack_user_id);
    if (!person) {
      await env.DB.prepare("DELETE FROM slack_digests WHERE id = ?").bind(row.id).run();
      return { outcome: "drop", status: 0, reason: "not-linked" };
    }
    reader = person.githubLogin;
  }
  const digest = await slackDigestFor(env, row.team_id, reader, row.last_sent_at ?? job.slot - DAY, job.slot);
  let result: SlackSendResult = { outcome: "sent", status: 0 };
  if (isEmpty(digest)) console.log({ ...log, team: row.team_id, kind: row.kind, outcome: "empty" });
  else {
    if (row.via === "email")
      result = await sendEmailDigest(
        env,
        { table: "slack_email_relays", column: "team_id", id: row.team_id },
        job.deliveryId,
        {
          version: 1,
          platform: "slack",
          kind: "digest",
          reader: reader!,
          tz: row.tz,
          slot: job.slot,
          digest,
        },
      );
    else {
      const token = await workspaceToken(env.DB, row.team_id, env.GITNOTIFY_MASTER_KEY);
      if (!token) result = { outcome: "drop", status: 0, reason: "no-token" };
      else
        try {
          let channel = row.channel_id;
          if (row.kind === "person") {
            const opened = await slackApi(
              token,
              "conversations.open",
              { users: row.slack_user_id },
              { maxWait: 0 },
            );
            const dm = opened.channel as { id?: string } | undefined;
            if (!opened.ok || !dm?.id)
              result = { outcome: "drop", status: 0, reason: opened.error ?? "no-channel" };
            else channel = dm.id;
          }
          if (result.outcome === "sent") {
            const message = renderSlackDigest(digest, { tz: row.tz, slot: job.slot });
            const posted = await slackApi(
              token,
              "chat.postMessage",
              {
                channel: channel!,
                attachments: JSON.stringify(message.attachments),
                link_names: false,
                unfurl_links: false,
                unfurl_media: false,
              },
              { maxWait: 0 },
            );
            result = posted.ok
              ? { outcome: "sent", status: 0 }
              : { outcome: "drop", status: 0, reason: posted.error ?? "bad_response" };
          }
        } catch (e) {
          if (!(e instanceof RetryLater)) throw e;
          result = { outcome: "retry", status: 0, after: e.after };
        }
    }
    console.log({
      ...log,
      team: row.team_id,
      kind: row.kind,
      outcome: result.outcome,
      ...(result.outcome === "drop" && row.via !== "email" ? { error: result.reason } : {}),
      status: result.status,
    });
  }
  if (result.outcome === "retry") return result;
  await env.DB.batch([
    env.DB.prepare(
      "INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
    ).bind(job.deliveryId, target, now),
    env.DB.prepare("UPDATE slack_digests SET last_sent_at = ? WHERE id = ?").bind(job.slot, row.id),
  ]);
  return result;
}

/** Saves a schedule and says when it's next. */
async function save(
  env: Env,
  s: {
    teamId: string;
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
    `INSERT INTO slack_digests (team_id, kind, slack_user_id, channel_id, via, tz, times, next_at, created_at, updated_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
     ON CONFLICT (team_id, kind, slack_user_id) DO UPDATE SET channel_id = excluded.channel_id, via = excluded.via,
       tz = excluded.tz, times = excluded.times, next_at = excluded.next_at, updated_at = excluded.updated_at`,
  )
    .bind(
      s.teamId,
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

function scheduledAt(tz: string, times: string[], next: number): string {
  return `at ${times.join(" and ")} (${tz}). Next: ${when(next)}. Skipped when there's nothing to say.`;
}

const LINK_FIRST = "Link your GitHub account first with `/gitnotify link`: your digest is about your work.";
const TIMES = "Times look like `09:00` or `09:00 21:00` (up to 4, 24-hour clock).";
const relaySpace = (id: string) => ({ table: "slack_email_relays", column: "team_id", id }) as const;

/** Digest commands share Discord's selection, schedule and email rules. */
export async function slackDigestCommand(
  env: Env,
  i: { teamId: string; userId: string; args: string[] },
  now = Date.now(),
): Promise<SlackReply> {
  const { teamId, userId } = i;
  const say = (text: string): SlackReply => ({ text });
  const notInstalled = `GitNotify isn't installed in this workspace. Add it again: ${env.PUBLIC_URL}/slack/install`;
  if ((await workspaceByTeam(env.DB, teamId))?.status !== "active") return say(notInstalled);
  const parsed = parseDigestArgs(i.args);
  const { sub, times, via, which, url } = parsed;
  if (sub === "team" || sub === "email") {
    if (!(await env.RL_COMMANDS.limit({ key: `slack:digest:${teamId}:${userId}` })).success)
      return say("Slow down a little. Try again in a minute.");
  }
  if (sub === "team" || sub === "email" || (sub === "off" && (which === "team" || which === "email"))) {
    const gate = await mayManage(env, teamId, userId);
    if (gate === "not-installed") return say(notInstalled);
    if (gate === "not-allowed")
      return say(
        `\`/gitnotify digest ${sub === "off" ? `off ${which}` : sub}\` needs a Slack workspace admin or owner, or the person who installed GitNotify.`,
      );
    if (gate === "unknown")
      return say("GitNotify couldn't check your Slack role just now. Try again in a minute.");
  }
  if (sub === "team" || sub === "me") {
    const person = sub === "me" ? await slackPersonByUser(env.DB, teamId, userId) : undefined;
    if (sub === "me" && !person) return say(LINK_FIRST);
    const tz = canonicalZone(parsed.tz);
    if (!tz)
      return say(`${code(parsed.tz || "?")} isn't a time zone. Use one like \`Europe/Berlin\` or \`UTC\`.`);
    if (!times) return say(TIMES);
    if (sub === "team") {
      const made = await digestChannel(env, teamId, userId, now);
      if ("problem" in made)
        return say(`GitNotify couldn't make its digest channel: ${mrkdwn(made.problem)}`);
      const next = await save(
        env,
        { ...i, kind: "team", channelId: made.id, via: "channel", tz, times },
        now,
      );
      await audit(env.DB, `slack:${userId}`, "digest.team", `${teamId}:${made.id}`);
      return say(`*Team digest on*\nIn <#${made.id}>, ${scheduledAt(tz, times, next)}`);
    }
    if (via === "email" && builtInEmail(env, teamId)) {
      if (!builtInAddress(env, person!.githubLogin))
        return say(
          `GitNotify has no email address for ${mrkdwn(person!.githubLogin)}. Ask whoever runs this GitNotify to add you. Until then, choose DM.`,
        );
      const test = await sendBuiltIn(env, {
        version: 1,
        platform: "slack",
        kind: "test",
        reader: person!.githubLogin,
        tz,
        slot: now,
      });
      if (test.outcome !== "sent")
        return say("The test email didn't go out. Try again in a minute, or choose DM.");
    } else if (via === "email" && (await loadRelay(env, relaySpace(teamId)))?.status !== "active")
      return say(
        "This workspace has no working email relay yet. An admin sets one up with `/gitnotify digest email`. Until then, choose DM.",
      );
    const next = await save(env, { ...i, kind: "person", via, tz, times }, now);
    await audit(env.DB, `slack:${userId}`, "digest.person", `${teamId}:${via}`);
    const by =
      via === "dm"
        ? "By DM"
        : builtInEmail(env, teamId)
          ? "By email"
          : "By email, through this workspace's relay (to the address it has for your GitHub login)";
    return say(
      `*Your digest is on*\n${by}, ${scheduledAt(tz, times, next)}\n_It holds only what involves you: incidents you own, reviews asked of you, your PRs with changes requested._`,
    );
  }
  if (sub === "email") {
    if (builtInEmail(env, teamId))
      return say(
        "This workspace uses GitNotify's own email: no relay needed. People turn it on with `/gitnotify digest me <time zone> email`.",
      );
    if (!url) {
      const secret = await newRelaySecret(env, relaySpace(teamId), now);
      await audit(env.DB, `slack:${userId}`, "digest.email.secret", teamId);
      return say(
        [
          "*Email digests: your own relay*",
          "GitNotify doesn't send email itself: a small relay Worker in *your* Cloudflare account sends from *your* domain, only to the addresses *you* list.",
          "",
          "*1.* Deploy the relay (steps in its README). *2.* Set its `GITNOTIFY_SECRET` to this, shown only once:",
          `\`\`\`\n${secret}\n\`\`\``,
          "*3.* Run `/gitnotify digest email <address>` with the relay's address. GitNotify sends you a signed test email.",
          "_A new secret replaces the old one: an existing relay stops until it has the new secret and passes the test._",
          `<${RELAY_REPO}|The relay and its README>`,
        ].join("\n"),
      );
    }
    const problem = relayUrlProblem(url);
    if (problem) return say(problem);
    const relay = await loadRelay(env, relaySpace(teamId));
    if (!relay)
      return say("Run `/gitnotify digest email` without an address first: it gives you the relay's secret.");
    const person = await slackPersonByUser(env.DB, teamId, userId);
    if (!person)
      return say(
        "Link your GitHub account with `/gitnotify link` first: the test email goes to your address on the relay.",
      );
    const r = await postRelay(
      url,
      relay.secret,
      `test:${teamId}:${now}`,
      {
        version: 1,
        platform: "slack",
        kind: "test",
        reader: person.githubLogin,
        tz: "UTC",
        slot: now,
      },
      2500,
    );
    const ok = r.status === 202;
    await saveRelayTest(env, relaySpace(teamId), url, ok, now);
    await audit(env.DB, `slack:${userId}`, ok ? "digest.email.on" : "digest.email.failed", teamId);
    return say(
      ok
        ? "*Email digests on*\nThe relay answered and sent you a test email. People can now choose email with `/gitnotify digest me <time zone> email`."
        : `*Email relay didn't work*\nThe test failed: ${mrkdwn(explainRelay(r).replaceAll("/digest email", "/gitnotify digest email").replaceAll("; ", ": ").replaceAll(";", ": "), 300)}.\nFix that and run this again.`,
    );
  }
  if (sub === "off") {
    if (!which)
      return say(
        "Say which: `/gitnotify digest off me`, `/gitnotify digest off team` or `/gitnotify digest off email`.",
      );
    if (which === "email") {
      await env.DB.prepare("DELETE FROM slack_email_relays WHERE team_id = ?").bind(teamId).run();
      const moved = await env.DB.prepare(
        "UPDATE slack_digests SET via = 'dm', updated_at = ? WHERE team_id = ? AND via = 'email'",
      )
        .bind(now, teamId)
        .run();
      await audit(env.DB, `slack:${userId}`, "digest.email.off", teamId);
      return say(
        `Email is off for this workspace and its secret is forgotten.${moved.meta.changes ? ` ${plural(moved.meta.changes, "person's digest")} moved to DM.` : ""}`,
      );
    }
    const r = await env.DB.prepare(
      "UPDATE slack_digests SET via = 'off', updated_at = ? WHERE team_id = ? AND kind = ? AND slack_user_id = ?",
    )
      .bind(now, teamId, which === "team" ? "team" : "person", which === "team" ? "" : userId)
      .run();
    return say(r.meta.changes ? "Off. Turn it on again any time." : "There was no digest to turn off.");
  }
  if (sub === "preview") {
    const person = await slackPersonByUser(env.DB, teamId, userId);
    if (!person && (await mayManage(env, teamId, userId)) !== "ok") return say(LINK_FIRST);
    const d = await slackDigestFor(env, teamId, person?.githubLogin, now - DAY, now);
    if (isEmpty(d))
      return say(
        person
          ? "Nothing involves you right now, so your digest would be skipped."
          : "Nothing to report right now.",
      );
    const saved = await env.DB.prepare(
      "SELECT tz FROM slack_digests WHERE team_id = ? AND kind = ? AND slack_user_id = ?",
    )
      .bind(teamId, person ? "person" : "team", person ? userId : "")
      .first<{ tz: string }>();
    return {
      text: "*Preview*, only you can see this.",
      attachments: renderSlackDigest(d, { tz: saved?.tz ?? "UTC", slot: now }).attachments,
    };
  }
  return say(
    [
      "*Digests*",
      "`/gitnotify digest team <time zone> [times]`: the team digest, in GitNotify's own private channel (workspace admin)",
      "`/gitnotify digest me <time zone> [times] [email]`: yours, by DM or email, only what involves you",
      "`/gitnotify digest email [relay address]`: email through your own relay (workspace admin)",
      "`/gitnotify digest off me|team|email` · `/gitnotify digest preview`",
      `${TIMES} Time zones look like \`Europe/Berlin\` or \`UTC\`.`,
    ].join("\n"),
  );
}

/** Reuse only the recorded private channel, otherwise make a private replacement. */
async function digestChannel(
  env: Env,
  team: string,
  userId: string,
  now: number,
): Promise<{ id: string } | { problem: string }> {
  const token = await workspaceToken(env.DB, team, env.GITNOTIFY_MASTER_KEY);
  if (!token) return { problem: "no-token" };
  try {
    const before = await env.DB.prepare(
      "SELECT channel_id FROM slack_digests WHERE team_id = ? AND kind = 'team' AND channel_id IS NOT NULL",
    )
      .bind(team)
      .first<{ channel_id: string }>();
    let channel: string | undefined;
    if (before) {
      const info = await slackApi(
        token,
        "conversations.info",
        { channel: before.channel_id },
        { maxWait: 0 },
      );
      if (channelStatus(info) === "private") channel = before.channel_id;
    }
    if (!channel) {
      for (let attempt = 1; attempt <= NAME_ATTEMPTS; attempt++) {
        const made = await slackApi(
          token,
          "conversations.create",
          { name: attempt === 1 ? "gn-digest" : `gn-digest-${attempt}`, is_private: true },
          { maxWait: 0 },
        );
        const ch = made.channel as { id?: string } | undefined;
        if (made.ok && ch?.id) {
          channel = ch.id;
          // Slack invites can fail after creation, so keep the channel for the next attempt.
          await env.DB.prepare(
            `INSERT INTO slack_digests (team_id, kind, slack_user_id, channel_id, via, tz, times, created_at, updated_at)
             VALUES (?, 'team', '', ?, 'off', 'UTC', '[]', ?, ?)
             ON CONFLICT (team_id, kind, slack_user_id) DO UPDATE SET channel_id = excluded.channel_id,
               updated_at = excluded.updated_at`,
          )
            .bind(team, channel, now, now)
            .run();
          break;
        }
        if (made.error !== "name_taken" || attempt === NAME_ATTEMPTS)
          return { problem: made.error ?? "bad_response" };
      }
    }
    if (!channel) return { problem: "name_taken" };
    const invited = await slackApi(token, "conversations.invite", { channel, users: userId }, { maxWait: 0 });
    if (!invited.ok && invited.error !== "already_in_channel")
      return { problem: invited.error ?? "bad_response" };
    try {
      await slackApi(
        token,
        "conversations.setPurpose",
        { channel, purpose: "GitNotify: the team digest of what needs attention" },
        { maxWait: 0 },
      );
    } catch {
      console.warn({ msg: "slack-digest", team, outcome: "purpose-failed" });
    }
    return { id: channel };
  } catch (e) {
    if (!(e instanceof RetryLater)) throw e;
    return { problem: "Slack asked to wait. Try again in a minute." };
  }
}
