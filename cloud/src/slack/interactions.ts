import type { Context } from "hono";
import type { FactJob, IntentJob, Job } from "../queue";
import { audit } from "../shared/audit";
import { changeIncidentOwner, incidentById, ownershipFollowUps, parseOwnershipId } from "../shared/ownership";
import { isSlackResponseUrl } from "./api";
import { code } from "./blocks";
import { forgetSlackPerson, slackPersonByUser } from "./people";
import { slackRoutesForRepo } from "./store";
import { mrkdwn } from "./text";
import { verifySlackRequest } from "./verify";

type Interaction = {
  type?: string;
  team?: { id?: string };
  user?: { id?: string };
  actions?: { action_id?: string }[];
  trigger_id?: string;
  response_url?: string;
};

/** Signed commands act only on GitNotify's own links and incident ownership. */
export async function handleSlackInteraction(c: Context<{ Bindings: Env }>) {
  const secret = c.env.SLACK_SIGNING_SECRET;
  if (!secret) return c.json({ error: "not configured" }, 503);
  const raw = await c.req.arrayBuffer();
  const ok = await verifySlackRequest(
    secret,
    c.req.header("x-slack-signature"),
    c.req.header("x-slack-request-timestamp"),
    raw,
  );
  if (!ok) {
    console.warn({ msg: "slack-interaction", outcome: "bad-signature" });
    return c.json({ error: "invalid request signature" }, 401);
  }
  let body: Interaction;
  try {
    const form = new URLSearchParams(new TextDecoder().decode(raw));
    const parsed: unknown = JSON.parse(form.get("payload") ?? "");
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw new Error("invalid payload");
    body = parsed as Interaction;
  } catch {
    return c.json({ error: "invalid JSON" }, 400);
  }
  if (body.type !== "block_actions") return c.body(null, 200);
  const team = typeof body.team?.id === "string" ? body.team.id : "";
  const user = typeof body.user?.id === "string" ? body.user.id : "";
  const id = body.actions?.[0]?.action_id;
  const actionId = typeof id === "string" ? id : "";
  if (!actionId || /^link-\d+$/.test(actionId)) return c.body(null, 200);
  const parsed = parseOwnershipId(actionId);
  if (parsed && (typeof body.trigger_id !== "string" || !/^[0-9A-Za-z.]{1,100}$/.test(body.trigger_id)))
    return c.json({ error: "invalid interaction" }, 400);
  const forget = /^forget:(yes|no):(.+)$/.exec(actionId);
  const log = {
    msg: "slack-interaction",
    team,
    user,
    action: parsed?.action ?? (forget ? `forget:${forget[1]}` : "unknown"),
    ...(parsed ? { incident: parsed.id } : {}),
  };
  const reply = (text: string, replaceOriginal = false, outcome = "answered") => {
    console.log({ ...log, outcome });
    if (typeof body.response_url !== "string" || !isSlackResponseUrl(body.response_url))
      console.warn({ ...log, outcome: "bad-response-url" });
    else
      c.executionCtx.waitUntil(
        fetch(body.response_url, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ response_type: "ephemeral", replace_original: replaceOriginal, text }),
        })
          .then(() => {})
          .catch(() => {
            console.warn({ ...log, outcome: "reply-failed" });
          }),
      );
    return c.body(null, 200);
  };
  if (forget) {
    if (!user || user !== forget[2])
      return reply("Only the person who ran `/gitnotify forget-me` can answer this.");
    if (forget[1] === "no") return reply("Nothing removed.", true);
    const { linked, records } = await forgetSlackPerson(c.env.DB, team, user);
    return reply(
      linked + records
        ? `Done: your GitNotify link in this workspace${linked ? "" : " (none existed)"} and ${records} notification record(s) are gone. GitNotify won't notify you here unless you link again.`
        : "Nothing to forget: GitNotify holds no link or notification records for you in this workspace.",
      true,
    );
  }
  if (!parsed) return reply("This button isn't recognised.");
  const row = await incidentById(c.env.DB, parsed.id);
  const resolved = "This incident is already resolved, so there's nothing to own.";
  if (row?.status !== "open") return reply(resolved);
  const clicker = await slackPersonByUser(c.env.DB, team, user);
  if (!clicker)
    return reply("Only people linked to GitNotify in this workspace can change who owns an incident.");
  if (!(await slackRoutesForRepo(c.env.DB, row.repo_id)).some((r) => r.teamId === team))
    return reply("This workspace doesn't follow that repository.");
  let newOwner = clicker.githubLogin;
  if (parsed.action === "give") {
    const target = await c.env.DB.prepare(
      "SELECT github_login FROM slack_people WHERE team_id = ? AND lower(github_login) = lower(?)",
    )
      .bind(team, parsed.to)
      .first<{ github_login: string }>();
    if (!target) return reply("That person isn't linked in this workspace.");
    newOwner = target.github_login;
  }
  const fresh = await changeIncidentOwner(c.env.DB, row, newOwner);
  if (!fresh) return reply(resolved);
  await audit(c.env.DB, `slack:${user}`, "incident.owner", `${row.id}:${newOwner}`);
  const interaction = `slack:${body.trigger_id}`;
  const out = ownershipFollowUps(fresh, { interaction, clicker: clicker.githubLogin, newOwner });
  const tag = { deliveryId: `own:${interaction}`, event: "interaction", repo: fresh.repo };
  const jobs: Job[] = [
    ...out.facts.map((f): FactJob => ({ ...tag, type: "fact", ...f })),
    ...out.intents.map((intent): IntentJob => ({ ...tag, type: "intent", intent })),
  ];
  try {
    await c.env.NOTIFY.sendBatch(jobs.map((j) => ({ body: j, contentType: "json" as const })));
  } catch {
    console.error({ ...log, outcome: "enqueue-failed" });
  }
  const what =
    row.kind === "ci" ? `CI on ${code(row.scope)}` : mrkdwn(row.label ?? `the ${row.scope} deploy`);
  return reply(
    newOwner === clicker.githubLogin
      ? `🔧 You own ${what} now. The cards will update in a moment.`
      : `👉 Handed ${what} to ${mrkdwn(newOwner)}. They'll hear about it if they're linked here.`,
    false,
    "owner-changed",
  );
}
