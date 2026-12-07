import { Hono } from "hono";
import { bodyLimit } from "hono/body-limit";
import { verifySignature } from "./core/github/verify";
import { onAuthorizationEvent, onInstallationEvent } from "./core/installations";
import { repositoryOf, route } from "./core/route";
import { loadRepoSettings, noteRepo } from "./core/store";
import { admin } from "./discord/admin";
import { connect } from "./discord/connect";
import { queueDueDigests } from "./discord/digest";
import { handleEvents } from "./discord/events";
import { checkGuilds, purgeRemoved } from "./discord/health";
import { handleInteraction } from "./discord/interactions";
import { applyAccessChange, removeGithubUser } from "./discord/store";
import { links } from "./links";
import { digest, notices } from "./ops";
import { handleQueue, type IngressJob, type Job } from "./queue";
import { isSelfRevoke } from "./shared/self-revokes";
import { slackAdmin } from "./slack/admin";
import { handleSlackCommand } from "./slack/commands";
import { slackConnect } from "./slack/connect";
import { queueDueSlackDigests } from "./slack/digest";
import { handleSlackEvents } from "./slack/events";
import { purgeRemovedWorkspaces } from "./slack/health";
import { slackInstall } from "./slack/install";
import { handleSlackInteraction } from "./slack/interactions";
import { removeSlackGithubUser } from "./slack/people";
import { applySlackAccessChange } from "./slack/store";
import { telegramAdmin } from "./telegram/admin";
import { telegramConnect } from "./telegram/connect";
import { queueDueTelegramDigests } from "./telegram/digest";
import { purgeRemovedGroups } from "./telegram/health";
import { removeTelegramGithubUser } from "./telegram/people";
import { applyTelegramAccessChange } from "./telegram/store";
import { handleTelegramWebhook } from "./telegram/webhook";

export { GuildDO } from "./discord/guild-do";
export { SlackWorkspaceDO } from "./slack/workspace-do";
export { TelegramGroupDO } from "./telegram/group-do";

/** Must match the daily trigger in wrangler.jsonc. */
const DAILY = "17 3 * * *";

const app = new Hono<{ Bindings: Env }>();

app.get("/", (c) => c.json({ service: "gitnotify", ok: true }));

/**
 * The GitHub App's webhook. Nothing is trusted until the signature over the raw bytes verifies. Events from a
 * tracked repository are recorded (a redelivery keeps its X-GitHub-Delivery and is refused), turned into core facts
 * and intents, queued, and answered with 202 well inside GitHub's 10 seconds. Logs carry ids and outcomes only.
 */
app.post(
  "/github",
  bodyLimit({ maxSize: 1024 * 1024, onError: (c) => c.json({ error: "payload too large" }, 413) }),
  async (c) => {
    const webhookSecret = c.env.GITHUB_WEBHOOK_SECRET;
    if (!webhookSecret) {
      console.error({ msg: "github", outcome: "not-configured" });
      return c.json({ error: "not configured" }, 503);
    }
    const raw = await c.req.arrayBuffer();
    if (!(await verifySignature(webhookSecret, raw, c.req.header("x-hub-signature-256")))) {
      console.warn({ msg: "github", outcome: "bad-signature" });
      return c.json({ error: "invalid signature" }, 401);
    }

    const event = c.req.header("x-github-event") ?? "";
    const delivery = c.req.header("x-github-delivery") ?? "";
    const log = { msg: "github", event, delivery };
    if (event === "ping") {
      console.log({ ...log, outcome: "pong" });
      return c.json({ ok: true }, 200);
    }
    if (!delivery) return c.json({ error: "missing X-GitHub-Delivery" }, 400);

    let payload: unknown;
    try {
      payload = JSON.parse(new TextDecoder().decode(raw));
    } catch {
      console.warn({ ...log, outcome: "bad-json" });
      return c.json({ error: "invalid JSON" }, 400);
    }

    // Installation lifecycle carries no repository: core records it, the Discord side removes or pauses routes.
    if (event === "installation" || event === "installation_repositories") {
      const change = await onInstallationEvent(c.env.DB, event, payload);
      const affected =
        (await applyAccessChange(c.env.DB, change)) +
        (await applySlackAccessChange(c.env.DB, change)) +
        (await applyTelegramAccessChange(c.env.DB, change));
      console.log({ ...log, outcome: `installation-${change.kind}`, affected });
      return c.json({ ok: true, access: change.kind }, 202);
    }

    if (event === "github_app_authorization") {
      const revoked = onAuthorizationEvent(payload);
      if (revoked && (await isSelfRevoke(c.env.DB, revoked.githubUserId))) {
        console.log({ ...log, outcome: "authorization-revoked-self" });
        return c.json({ ok: true }, 202);
      }
      const removed = revoked
        ? (await removeGithubUser(c.env.DB, revoked.githubUserId, revoked.login)) +
          (await removeSlackGithubUser(c.env.DB, revoked.githubUserId, revoked.login)) +
          (await removeTelegramGithubUser(c.env.DB, revoked.githubUserId, revoked.login))
        : 0;
      console.log({ ...log, outcome: revoked ? "authorization-revoked" : "ignored", removed });
      return c.json({ ok: true }, 202);
    }

    const repo = repositoryOf(payload);
    const settings = repo ? await loadRepoSettings(c.env.DB, repo.id) : undefined;
    const routed = route(settings, event, payload, delivery);
    if (routed.kind === "ignored") {
      console.log({ ...log, repo: routed.repo?.id, outcome: "ignored", reason: routed.reason });
      return c.json({ ok: true, ignored: routed.reason }, 202);
    }
    await noteRepo(c.env.DB, routed.repo);

    const recorded = await c.env.DB.prepare(
      "INSERT INTO deliveries (id, received_at) VALUES (?, ?) ON CONFLICT DO NOTHING",
    )
      .bind(delivery, Date.now())
      .run();
    if (recorded.meta.changes === 0) {
      console.log({ ...log, repo: routed.repo.id, outcome: "duplicate" });
      return c.json({ ok: true, duplicate: true }, 202);
    }

    const tag = { deliveryId: delivery, event, repo: routed.repo.fullName };
    const jobs: IngressJob[] = [
      ...routed.facts.map((f) => ({ ...tag, type: "fact" as const, ...f })),
      ...routed.intents.map((intent) => ({ ...tag, type: "intent" as const, intent })),
    ];
    try {
      await c.env.NOTIFY.sendBatch(jobs.map((body) => ({ body, contentType: "json" as const })));
    } catch (e) {
      // Forget the delivery so a redelivery from GitHub's "Recent deliveries" goes through.
      await c.env.DB.prepare("DELETE FROM deliveries WHERE id = ?").bind(delivery).run();
      console.error({ ...log, repo: routed.repo.id, outcome: "enqueue-failed", error: String(e) });
      return c.json({ error: "could not queue" }, 500);
    }
    const targets = jobs.map((j) => (j.type === "fact" ? j.entity : j.intent.kind));
    console.log({ ...log, repo: routed.repo.id, outcome: "queued", targets });
    return c.json({ ok: true, queued: jobs.length }, 202);
  },
);

/** Discord's interactions endpoint: incident ownership buttons (see src/discord/interactions.ts). */
app.post(
  "/discord/interactions",
  bodyLimit({ maxSize: 64 * 1024, onError: (c) => c.json({ error: "payload too large" }, 413) }),
  handleInteraction,
);

/** Discord Webhook Events: learns which servers install GitNotify (APPLICATION_AUTHORIZED). */
app.post(
  "/discord/events",
  bodyLimit({ maxSize: 64 * 1024, onError: (c) => c.json({ error: "payload too large" }, 413) }),
  handleEvents,
);

/** Slack: slash commands, the Events API and interactivity. Each checks X-Slack-Signature over the raw body. */
app.post(
  "/slack/commands",
  bodyLimit({ maxSize: 64 * 1024, onError: (c) => c.json({ error: "payload too large" }, 413) }),
  handleSlackCommand,
);
app.post(
  "/slack/events",
  bodyLimit({ maxSize: 64 * 1024, onError: (c) => c.json({ error: "payload too large" }, 413) }),
  handleSlackEvents,
);
app.post(
  "/slack/interactions",
  bodyLimit({ maxSize: 64 * 1024, onError: (c) => c.json({ error: "payload too large" }, 413) }),
  handleSlackInteraction,
);

app.post(
  "/telegram/webhook",
  bodyLimit({ maxSize: 64 * 1024, onError: (c) => c.json({ error: "payload too large" }, 413) }),
  handleTelegramWebhook,
);

/** The /github connect web flow (served on the public domain). */
app.route("/", links);
app.route("/", slackConnect);
app.route("/", telegramConnect);
app.route("/", connect);

/** Adding GitNotify to a Slack workspace: /slack/install and /slack/oauth. */
app.route("/", slackInstall);

/** Operator tooling (bearer ADMIN_TOKEN) until servers set themselves up from Discord. */
app.route("/admin", admin);
app.route("/admin", slackAdmin);
app.route("/admin", telegramAdmin);

app.notFound((c) => c.json({ error: "not found" }, 404));

/** Forget delivery ids and the DM ledger after 7 days (GitHub only redelivers within 3); state after 30. */
export async function purge(env: Env, now = Date.now()): Promise<void> {
  const day = 24 * 60 * 60 * 1000;
  await env.DB.batch([
    env.DB.prepare("DELETE FROM deliveries WHERE received_at < ?").bind(now - 7 * day),
    env.DB.prepare("DELETE FROM sends WHERE sent_at < ?").bind(now - 7 * day),
    env.DB.prepare("DELETE FROM entities WHERE updated_at < ?").bind(now - 30 * day),
    env.DB.prepare("DELETE FROM discord_messages WHERE updated_at < ?").bind(now - 30 * day),
    env.DB.prepare("DELETE FROM slack_messages WHERE updated_at < ?").bind(now - 30 * day),
    env.DB.prepare("DELETE FROM telegram_messages WHERE updated_at < ?").bind(now - 30 * day),
    env.DB.prepare("DELETE FROM merges WHERE merged_at < ?").bind(now - 30 * day),
    env.DB.prepare("DELETE FROM incidents WHERE status = 'resolved' AND updated_at < ?").bind(now - 30 * day),
    env.DB.prepare("DELETE FROM link_sessions WHERE expires_at < ?").bind(now - day),
    env.DB.prepare("DELETE FROM slack_install_sessions WHERE expires_at < ?").bind(now - day),
  ]);
  console.log({ msg: "purge", outcome: "done" });
}

export default {
  fetch: app.fetch,
  queue: (batch, env, _ctx) => handleQueue(batch, env),
  // Every 15 minutes: digests that are due and the operator's install notices. Daily (17 3 * * *): retention, servers
  // that removed GitNotify, then the operator's digest.
  scheduled: (controller, env, ctx) =>
    ctx.waitUntil(
      controller.cron === DAILY
        ? Promise.all([
            purge(env),
            checkGuilds(env).then(() => purgeRemoved(env.DB)),
            purgeRemovedWorkspaces(env.DB),
            purgeRemovedGroups(env.DB),
          ]).then(() =>
            digest(env).catch((e) => console.error({ msg: "ops", outcome: "error", error: String(e) })),
          )
        : Promise.all([
            notices(env).catch((e) => console.error({ msg: "ops", outcome: "error", error: String(e) })),
            queueDueDigests(env).then((queued) => console.log({ msg: "digests", outcome: "queued", queued })),
            queueDueSlackDigests(env).then((queued) =>
              console.log({ msg: "slack-digests", outcome: "queued", queued }),
            ),
            queueDueTelegramDigests(env).then((queued) =>
              console.log({ msg: "telegram-digests", outcome: "queued", queued }),
            ),
          ]),
    ),
} satisfies ExportedHandler<Env, Job>;
