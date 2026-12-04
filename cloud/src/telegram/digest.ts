import { type Digest, type DigestIncident, type DigestPr, isEmpty } from "../core/digest";
import { localLabel, nextOccurrence } from "../core/schedule";
import { audit } from "../shared/audit";
import {
  canonicalZone,
  type DueDigest,
  digestForRepos,
  parseDigestArgs,
  queueScheduledDigests,
} from "../shared/digest";
import {
  builtInAddress,
  builtInEmail,
  explainRelay,
  loadRelay,
  newRelaySecret,
  postRelay,
  RELAY_REPO,
  randomRelaySecret,
  relayUrlProblem,
  saveRelayTest,
  sendBuiltIn,
  sendEmailDigest,
} from "../shared/email";
import { telegramApi } from "./api";
import { card, code, type TelegramMessage, when } from "./cards";
import { DM_FAILED, NOT_LINKED, UNKNOWN_ROLE } from "./commands";
import type { TelegramSendResult } from "./deliver";
import { mayManageGroup } from "./gate";
import { telegramPersonByUser } from "./people";
import { label, plural, since } from "./render";
import { groupByChat } from "./store";
import { html } from "./text";

const DAY = 24 * 60 * 60 * 1000;
type Row = DueDigest & {
  chat_id: number;
  kind: "team" | "person";
  telegram_user_id: number;
  thread_id: number | null;
  via: "group" | "dm" | "email" | "off";
  last_sent_at: number | null;
};

const PER_SECTION = 8;

/**
 * Digests in Telegram (T5 of #7), as Slack's (src/slack/digest.ts) and Discord's (#3): a team digest posted in the
 * group or in the forum topic it was turned on in, and personal digests by private message or email for people
 * linked in the group. The cron moves each due schedule on and queues one job per send. The job claims
 * `telegram-digest:<id>:<slot>` in `sends`, so a retry or an overlapping cron never sends twice.
 */

export type TelegramDigestJob = {
  type: "telegram-digest";
  id: number;
  /** The scheduled instant this send is for (UTC ms). */
  slot: number;
  deliveryId: string;
  event: string;
  repo: string;
};

/** What `/digest …` answers in the group: HTML text, and a keyboard for the Start button when one is needed. */
export type TelegramDigestReply = {
  text: string;
  reply_markup?: { inline_keyboard: { text: string; url: string }[][] };
};

/** One digest as an HTML message within 4096 characters. A digest has no buttons. */
export function renderTelegramDigest(d: Digest, opts: { tz: string; slot: number }): TelegramMessage {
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
    heading: `📬 ${d.reader ? "Your GitNotify digest" : "GitNotify digest"} · ${localLabel(opts.slot, opts.tz)}`,
    lines: [counts.join(" · ")],
    sections: sections.map((text) => text.replace(/tg:\/\//gi, "tg:⁠//")),
    footer: `${html(opts.tz)} · /digest ${d.reader ? "me" : "team"} changes it`,
    buttons: [],
  });
}

function section<T>(title: string, items: T[], line: (t: T) => string): string | undefined {
  if (!items.length) return undefined;
  const shown = items.slice(0, PER_SECTION).map((t) => `• ${line(t)}`);
  const more = items.length - PER_SECTION;
  return [`<b>${title}</b>`, ...shown, ...(more > 0 ? [`<i>… and ${more} more</i>`] : [])].join("\n");
}

function incidentLine(i: DigestIncident, now: number): string {
  const owner = i.owner ? ` · owner ${html(i.owner)}` : "";
  const from = i.pr ? ` · from #${i.pr}` : "";
  return `${label(i)} in ${html(i.repo)}${owner} · broken ${since(i.openedAt, now)} · ${plural(i.failures, "failed run")}${from}`;
}

function fixedLine(i: DigestIncident): string {
  return `${label(i)} in ${html(i.repo)}${i.resolvedNumber ? ` · fixed by run #${i.resolvedNumber}` : ""}`;
}

function prLine(p: DigestPr, now: number, who: string): string {
  return `${html(p.repo)} #${p.number} ${html(p.title, 90)} · by ${html(p.author)} · ${who} ${p.people.map((l) => html(l)).join(", ")} · ${since(p.since, now)}`;
}

/** A group's digest now, for its team or one linked person: only repositories routed there and not paused. */
export async function telegramDigestFor(
  env: Env,
  chatId: number,
  reader: string | undefined,
  sinceMs: number,
  now: number,
): Promise<Digest> {
  const { results } = await env.DB.prepare(
    "SELECT DISTINCT repo_id FROM telegram_routes WHERE chat_id = ? AND paused = 0",
  )
    .bind(chatId)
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
export async function queueDueTelegramDigests(env: Env, now = Date.now()): Promise<number> {
  const { results } = await env.DB.prepare(
    "SELECT * FROM telegram_digests WHERE via != 'off' AND next_at <= ? ORDER BY next_at LIMIT 200",
  )
    .bind(now)
    .all<Row>();
  return queueScheduledDigests(
    results,
    async (row, next) => {
      const moved = await env.DB.prepare(
        "UPDATE telegram_digests SET next_at = ? WHERE id = ? AND next_at = ?",
      )
        .bind(next, row.id, row.next_at)
        .run();
      return !!moved.meta.changes;
    },
    async (row) => {
      const job: TelegramDigestJob = {
        type: "telegram-digest",
        id: row.id,
        slot: row.next_at!,
        deliveryId: `telegram-digest:${row.id}:${row.next_at}`,
        event: "digest",
        repo: "-",
      };
      await env.NOTIFY.send(job, { contentType: "json" });
    },
    now,
  );
}

/** Deliver one slot and claim it after any permanent outcome, as Slack and Discord do. */
export async function deliverTelegramDigest(
  env: Env,
  job: TelegramDigestJob,
  now = Date.now(),
): Promise<TelegramSendResult> {
  const row = await env.DB.prepare("SELECT * FROM telegram_digests WHERE id = ?").bind(job.id).first<Row>();
  if (!row || row.via === "off") return { outcome: "drop", status: 0, reason: "no-digest" };
  const log = { msg: "telegram-digest", digest: job.id, slot: job.slot, chat: row.chat_id, kind: row.kind };
  const target =
    row.kind === "team"
      ? `telegram-group:${row.chat_id}:${row.thread_id ?? 0}`
      : `telegram-${row.via}:${row.chat_id}:${row.telegram_user_id}`;
  if (
    await env.DB.prepare("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
      .bind(job.deliveryId, target)
      .first()
  ) {
    console.log({ ...log, outcome: "already-sent" });
    return { outcome: "sent", status: 0 };
  }
  if ((await groupByChat(env.DB, row.chat_id))?.status !== "active")
    return { outcome: "drop", status: 0, reason: "group-removed" };
  let reader: string | undefined;
  if (row.kind === "person") {
    const person = await telegramPersonByUser(env.DB, row.chat_id, row.telegram_user_id);
    if (!person) {
      await env.DB.prepare("DELETE FROM telegram_digests WHERE id = ?").bind(row.id).run();
      return { outcome: "drop", status: 0, reason: "not-linked" };
    }
    reader = person.githubLogin;
  }
  const digest = await telegramDigestFor(
    env,
    row.chat_id,
    reader,
    row.last_sent_at ?? job.slot - DAY,
    job.slot,
  );
  let result: TelegramSendResult = { outcome: "sent", status: 0 };
  if (isEmpty(digest)) console.log({ ...log, outcome: "empty" });
  else {
    if (row.via === "email")
      result = await sendEmailDigest(
        env,
        { table: "telegram_email_relays", column: "chat_id", id: String(row.chat_id) },
        job.deliveryId,
        {
          version: 1,
          platform: "telegram",
          kind: "digest",
          reader: reader!,
          tz: row.tz,
          slot: job.slot,
          digest,
        },
      );
    else if (!env.TELEGRAM_BOT_TOKEN) result = { outcome: "drop", status: 0, reason: "no-token" };
    else {
      const { text } = renderTelegramDigest(digest, { tz: row.tz, slot: job.slot });
      const params = {
        chat_id: row.chat_id,
        text,
        parse_mode: "HTML",
        link_preview_options: { is_disabled: true },
        ...(row.kind === "team" && row.thread_id !== null ? { message_thread_id: row.thread_id } : {}),
      };
      if (row.kind === "team") {
        const id = env.TELEGRAM_GROUP_DO.idFromName(String(row.chat_id));
        result = await env.TELEGRAM_GROUP_DO.get(id).notify(row.chat_id, params);
      } else {
        const r = await telegramApi(env.TELEGRAM_BOT_TOKEN, "sendMessage", {
          ...params,
          chat_id: row.telegram_user_id,
        });
        result = r.ok
          ? { outcome: "sent", status: 0 }
          : r.error_code === 403
            ? { outcome: "drop", status: 403, reason: "dm-blocked" }
            : r.error_code === 429
              ? { outcome: "retry", status: 429, after: r.parameters?.retry_after ?? 30 }
              : !r.error_code || r.error_code >= 500
                ? { outcome: "retry", status: r.error_code ?? 0, after: 30 }
                : { outcome: "drop", status: r.error_code, reason: "refused" };
      }
    }
    console.log({
      ...log,
      outcome: result.outcome,
      ...(result.outcome === "drop" ? { reason: result.reason } : {}),
    });
  }
  if (result.outcome === "retry") return result;
  await env.DB.batch([
    env.DB.prepare(
      "INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
    ).bind(job.deliveryId, target, now),
    env.DB.prepare("UPDATE telegram_digests SET last_sent_at = ? WHERE id = ?").bind(job.slot, row.id),
  ]);
  return result;
}

/** `/digest …` in a group. Every refusal happens before any Telegram or relay call. */
export async function telegramDigestCommand(
  env: Env,
  i: { chatId: number; userId: number; threadId: number | null; title: string | null; args: string[] },
  now = Date.now(),
): Promise<TelegramDigestReply> {
  const { chatId, userId } = i;
  const say = (text: string): TelegramDigestReply => ({ text });
  const parsed = parseDigestArgs(i.args);
  const { sub, times, via, which, url } = parsed;
  if (sub === "team" || sub === "email") {
    if (!(await env.RL_COMMANDS.limit({ key: `telegram:digest:${chatId}:${userId}` })).success)
      return say("Slow down a little. Try again in a minute.");
  }
  if (sub === "team" || sub === "email" || (sub === "off" && (which === "team" || which === "email"))) {
    const gate = await mayManageGroup(env, chatId, userId);
    if (gate === "not-allowed")
      return say(`/digest ${sub === "off" ? `off ${which}` : sub} needs a group admin.`);
    if (gate === "unknown") return say(UNKNOWN_ROLE);
  }
  const startButton = (): NonNullable<TelegramDigestReply["reply_markup"]> => ({
    inline_keyboard: [
      [{ text: "Open GitNotify", url: `https://t.me/${env.TELEGRAM_BOT_USERNAME}?start=digest` }],
    ],
  });
  const sendPrivate = (text: string, reply_markup?: TelegramDigestReply["reply_markup"]) =>
    telegramApi(env.TELEGRAM_BOT_TOKEN, "sendMessage", {
      chat_id: userId,
      text,
      parse_mode: "HTML",
      link_preview_options: { is_disabled: true },
      ...(reply_markup ? { reply_markup } : {}),
    });
  const privateRefusal = (blocked: boolean, text = DIGEST_DM_BLOCKED): TelegramDigestReply =>
    blocked ? { text, reply_markup: startButton() } : say(DM_FAILED);
  if (sub === "team" || sub === "me") {
    const person = sub === "me" ? await telegramPersonByUser(env.DB, chatId, userId) : undefined;
    if (sub === "me" && !person) return say(NOT_LINKED);
    const tz = canonicalZone(parsed.tz);
    if (!tz)
      return say(
        `${code(parsed.tz || "?")} isn't a time zone. Use one like <code>Europe/Berlin</code> or <code>UTC</code>.`,
      );
    if (!times) return say(TIMES);
    if (sub === "team") {
      const next = await save(env, { ...i, kind: "team", via: "group", tz, times }, now);
      await audit(env.DB, `telegram:${userId}`, "digest.team", `${chatId}:${i.threadId ?? 0}`);
      return say(
        `<b>Team digest on</b>\nIn this ${i.threadId === null ? "group" : "topic"}, ${scheduledAt(tz, times, next)}`,
      );
    }
    if (via === "dm") {
      const r = await sendPrivate(
        `GitNotify will send your digest from <b>${html(i.title)}</b> here. Run /digest off me in that group to stop it.`,
      );
      if (!r.ok) return privateRefusal(r.error_code === 403);
    } else if (builtInEmail(env, String(chatId))) {
      if (!builtInAddress(env, person!.githubLogin))
        return say(
          `GitNotify has no email address for ${html(person!.githubLogin)}. Ask whoever runs this GitNotify to add you. Until then, choose DM.`,
        );
      const r = await sendBuiltIn(env, {
        version: 1,
        platform: "telegram",
        kind: "test",
        reader: person!.githubLogin,
        tz,
        slot: now,
      });
      if (r.outcome !== "sent")
        return say("The test email didn't go out. Try again in a minute, or choose DM.");
    } else if ((await loadRelay(env, relaySpace(chatId)))?.status !== "active") {
      return say(
        "This group has no working email relay yet. An admin sets one up with /digest email. Until then, choose DM.",
      );
    }
    const next = await save(env, { ...i, kind: "person", via, tz, times }, now);
    await audit(env.DB, `telegram:${userId}`, "digest.person", `${chatId}:${via}`);
    const by =
      via === "dm"
        ? "By private message"
        : builtInEmail(env, String(chatId))
          ? "By email"
          : "By email, through this group's relay (to the address it has for your GitHub login)";
    return say(
      `<b>Your digest is on</b>\n${by}, ${scheduledAt(tz, times, next)}\n<i>It holds only what involves you: incidents you own, reviews asked of you, your PRs with changes requested.</i>`,
    );
  }
  if (sub === "email") {
    if (builtInEmail(env, String(chatId)))
      return say(
        "This group uses GitNotify's own email: no relay needed. People turn it on with /digest me &lt;time zone&gt; email.",
      );
    if (!url) {
      const secret = randomRelaySecret();
      const r = await sendPrivate(
        [
          `<b>Email digests for ${html(i.title)}: your own relay</b>`,
          "GitNotify doesn't send email itself: a small relay Worker in <b>your</b> Cloudflare account sends from <b>your</b> domain, only to the addresses <b>you</b> list.",
          "",
          "<b>1.</b> Deploy the relay (steps in its README). <b>2.</b> Set its <code>GITNOTIFY_SECRET</code> to this, shown only once:",
          `<pre>${secret}</pre>`,
          "<b>3.</b> Run <code>/digest email &lt;address&gt;</code> in the group with the relay's address. GitNotify sends you a signed test email.",
          "<i>A new secret replaces the old one: an existing relay stops until it has the new secret and passes the test.</i>",
        ].join("\n"),
        { inline_keyboard: [[{ text: "The relay and its README", url: RELAY_REPO }]] },
      );
      if (!r.ok) return privateRefusal(r.error_code === 403, RELAY_BLOCKED);
      await newRelaySecret(env, relaySpace(chatId), now, secret);
      await audit(env.DB, `telegram:${userId}`, "digest.email.secret", String(chatId));
      return say("GitNotify sent you the relay's secret in a private message.");
    }
    const problem = relayUrlProblem(url);
    if (problem) return say(problem);
    const relay = await loadRelay(env, relaySpace(chatId));
    if (!relay)
      return say(
        "Run /digest email without an address first: GitNotify sends you the relay's secret privately.",
      );
    const person = await telegramPersonByUser(env.DB, chatId, userId);
    if (!person)
      return say(
        "Link your GitHub account with /link first: the test email goes to your address on the relay.",
      );
    const r = await postRelay(
      url,
      relay.secret,
      `test:${chatId}:${now}`,
      {
        version: 1,
        platform: "telegram",
        kind: "test",
        reader: person.githubLogin,
        tz: "UTC",
        slot: now,
      },
      2500,
    );
    const ok = r.status === 202;
    await saveRelayTest(env, relaySpace(chatId), url, ok, now);
    await audit(env.DB, `telegram:${userId}`, ok ? "digest.email.on" : "digest.email.failed", String(chatId));
    return say(
      ok
        ? "<b>Email digests on</b>\nThe relay answered and sent you a test email. People can now choose email with /digest me &lt;time zone&gt; email."
        : `<b>Email relay didn't work</b>\nThe test failed: ${html(explainRelay(r).replaceAll("`", "").replaceAll("; ", ": ").replaceAll(";", ": "), 300)}.\nFix that and run this again.`,
    );
  }
  if (sub === "off") {
    if (!which) return say("Say which: /digest off me, /digest off team or /digest off email.");
    if (which === "email") {
      await env.DB.prepare("DELETE FROM telegram_email_relays WHERE chat_id = ?").bind(chatId).run();
      const r = await env.DB.prepare(
        "UPDATE telegram_digests SET via = 'off', updated_at = ? WHERE chat_id = ? AND kind = 'person' AND via = 'email'",
      )
        .bind(now, chatId)
        .run();
      await audit(env.DB, `telegram:${userId}`, "digest.email.off", String(chatId));
      return say(
        `Email digests are off. Turned off for ${plural(r.meta.changes, "person")}, who can turn theirs back on with /digest me.`,
      );
    }
    const r = await env.DB.prepare(
      "UPDATE telegram_digests SET via = 'off', updated_at = ? WHERE chat_id = ? AND kind = ? AND telegram_user_id = ?",
    )
      .bind(now, chatId, which === "team" ? "team" : "person", which === "team" ? 0 : userId)
      .run();
    return say(r.meta.changes ? "Off. Turn it on again any time." : "There was no digest to turn off.");
  }
  if (sub === "preview") {
    const person = await telegramPersonByUser(env.DB, chatId, userId);
    if (!person) {
      const gate = await mayManageGroup(env, chatId, userId);
      if (gate === "not-allowed") return say(NOT_LINKED);
      if (gate === "unknown") return say(UNKNOWN_ROLE);
    }
    const d = await telegramDigestFor(env, chatId, person?.githubLogin, now - DAY, now);
    if (isEmpty(d))
      return say(
        person
          ? "Nothing involves you right now, so your digest would be skipped."
          : "Nothing to report right now.",
      );
    const saved = await env.DB.prepare(
      "SELECT tz FROM telegram_digests WHERE chat_id = ? AND kind = ? AND telegram_user_id = ?",
    )
      .bind(chatId, person ? "person" : "team", person ? userId : 0)
      .first<{ tz: string }>();
    const message = renderTelegramDigest(d, { tz: saved?.tz ?? "UTC", slot: now });
    if (!person) return say(message.text);
    const r = await sendPrivate(message.text);
    return r.ok
      ? say("GitNotify sent you a preview of your digest in a private message.")
      : privateRefusal(r.error_code === 403);
  }
  return say(
    [
      "<b>Digests</b>",
      "/digest team &lt;time zone&gt; [times]: the team digest, in this group or the topic you run it in (group admin)",
      "/digest me &lt;time zone&gt; [times] [email]: yours, by private message or email, only what involves you",
      "/digest email [relay address]: email through your own relay (group admin)",
      "/digest off me|team|email · /digest preview",
      `${TIMES} Time zones look like <code>Europe/Berlin</code> or <code>UTC</code>.`,
    ].join("\n"),
  );
}

const TIMES = "Times look like <code>09:00</code> or <code>09:00 21:00</code> (up to 4, 24-hour clock).";
const DIGEST_DM_BLOCKED =
  "GitNotify can only send your digest privately. Open a chat with GitNotify and press Start, then try again here.";
const RELAY_BLOCKED =
  "GitNotify can only send you the relay's secret privately. Open a chat with GitNotify and press Start, then run /digest email here again.";
const relaySpace = (id: number) =>
  ({ table: "telegram_email_relays", column: "chat_id", id: String(id) }) as const;

async function save(
  env: Env,
  s: {
    chatId: number;
    userId: number;
    threadId: number | null;
    kind: "team" | "person";
    via: "group" | "dm" | "email";
    tz: string;
    times: string[];
  },
  now: number,
): Promise<number> {
  const next = nextOccurrence(now, s.tz, s.times);
  await env.DB.prepare(`INSERT INTO telegram_digests (chat_id, kind, telegram_user_id, thread_id, via, tz, times, next_at, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT (chat_id, kind, telegram_user_id) DO UPDATE SET thread_id = excluded.thread_id, via = excluded.via,
      tz = excluded.tz, times = excluded.times, next_at = excluded.next_at, updated_at = excluded.updated_at`)
    .bind(
      s.chatId,
      s.kind,
      s.kind === "team" ? 0 : s.userId,
      s.kind === "team" ? s.threadId : null,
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
  return `at ${times.join(" and ")} (${html(tz)}). Next: ${when(next)}. Skipped when there's nothing to say.`;
}
