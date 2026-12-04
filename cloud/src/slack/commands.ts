import type { Context } from "hono";
import { audit } from "../shared/audit";
import { builtInEmail } from "../shared/email";
import { createLinkSession } from "../shared/link";
import type { Block, SlackMessage } from "./blocks";
import { slackDigestCommand } from "./digest";
import { mayManage } from "./gate";
import { SLACK_USER_ID, setSlackNotify, slackPeopleIn } from "./people";
import type { SlackRepairJob, SlackSetupJob } from "./setup";
import { slackConnectedRepos, workspaceByTeam } from "./store";
import { mrkdwn, parseCommand, SUBCOMMANDS, type Subcommand } from "./text";
import { verifySlackRequest } from "./verify";

/** One `/gitnotify` command with subcommands. */
const WHAT: Record<Subcommand, string> = {
  connect: "sign in to GitHub and connect repositories you administer",
  setup: "create the private channels for connected repositories",
  status: "what GitNotify follows in this workspace",
  repair: "recreate anything GitNotify set up that was deleted or moved",
  link: "link your GitHub account here",
  notify: "choose how you are notified: mention, DM or off",
  digest: "a team digest in a private channel, or yours by DM",
  "forget-me": "remove your link and notification records here",
  help: "this list",
};
const LIVE: readonly Subcommand[] = SUBCOMMANDS;

function help(): string {
  return [
    "*GitNotify*",
    "Live cards for pull requests, CI and deploys, edited in place instead of a stream of messages.",
    "",
    ...SUBCOMMANDS.map((s) => `\`/gitnotify ${s}\`: ${WHAT[s]}${LIVE.includes(s) ? "" : " (coming soon)"}`),
  ].join("\n");
}

async function status(env: Env, teamId: string, userId: string): Promise<string> {
  const w = await workspaceByTeam(env.DB, teamId);
  if (w?.status !== "active")
    return `GitNotify isn't installed in this workspace. Add it again: ${env.PUBLIC_URL}/slack/install`;
  const day = new Date(w.installedAt).toISOString().slice(0, 10);
  const repos = await slackConnectedRepos(env.DB, teamId);
  const { results: routes } = await env.DB.prepare(
    "SELECT repo_id, kind, channel_id, paused, needs_repair FROM slack_routes WHERE team_id = ?",
  )
    .bind(teamId)
    .all<{ repo_id: number; kind: string; channel_id: string; paused: number; needs_repair: number }>();
  const followed = repos.filter((r) => r.routed);
  const pending = repos.filter((r) => !r.routed);
  const lines = [
    `*GitNotify status* for ${mrkdwn(w.teamName)}`,
    `Installed by <@${w.installedBy}> on ${day}`,
  ];
  if (!followed.length)
    lines.push("*Follows nothing yet.* Run `/gitnotify connect`, then `/gitnotify setup`.");
  for (const repo of followed) {
    const rr = routes.filter((r) => r.repo_id === repo.repoId);
    lines.push(
      `• ${mrkdwn(repo.fullName)}: activity <#${rr.find((r) => r.kind === "activity")?.channel_id}> · deploys <#${rr.find((r) => r.kind === "deploys")?.channel_id}>${
        rr.some((r) => r.needs_repair)
          ? " ⚠️ needs `/gitnotify repair`"
          : rr.some((r) => r.paused)
            ? " ⏸️ paused (GitHub access suspended)"
            : ""
      }`,
    );
  }
  if (pending.length)
    lines.push(
      "",
      "*Connected, not set up yet* (run `/gitnotify setup`)",
      ...pending.map((r) => `• ${mrkdwn(r.fullName)}`),
    );
  const people = await slackPeopleIn(env.DB, teamId);
  const me = people.find((p) => p.slackUserId === userId);
  lines.push(
    "",
    `*People linked:* ${people.length} ${me ? `(including you, as ${mrkdwn(me.githubLogin)}, notified by ${me.notify === "dm" ? "DM" : me.notify})` : "(you aren't linked: `/gitnotify link`)"}`,
  );
  const team = await env.DB.prepare(
    "SELECT channel_id, tz, times FROM slack_digests WHERE team_id = ? AND kind = 'team' AND via != 'off'",
  )
    .bind(teamId)
    .first<{ channel_id: string; tz: string; times: string }>();
  const personal = await env.DB.prepare(
    "SELECT count(*) n FROM slack_digests WHERE team_id = ? AND kind = 'person' AND via != 'off'",
  )
    .bind(teamId)
    .first<{ n: number }>();
  const relay = await env.DB.prepare("SELECT status FROM slack_email_relays WHERE team_id = ?")
    .bind(teamId)
    .first<{ status: string }>();
  const relayText: Record<string, string> = {
    active: "on",
    pending: "set up, not tested yet (`/gitnotify digest email <address>`)",
    paused: "⏸️ paused after failures (test it again with `/gitnotify digest email <address>`)",
  };
  lines.push(
    `*Digests:* ${team ? `team digest in <#${team.channel_id}> at ${(JSON.parse(team.times) as string[]).join(", ")} (${mrkdwn(team.tz)})` : "no team digest (`/gitnotify digest team`)"} · ${personal?.n ?? 0} personal · email ${builtInEmail(env, teamId) ? "built in" : relay ? relayText[relay.status] : "off (`/gitnotify digest email`)"}`,
  );
  return lines.join("\n");
}

export async function handleSlackCommand(c: Context<{ Bindings: Env }>) {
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
    console.warn({ msg: "slack-command", outcome: "bad-signature" });
    return c.json({ error: "invalid request signature" }, 401);
  }
  const form = new URLSearchParams(new TextDecoder().decode(raw));
  if (form.get("ssl_check") === "1") return c.body(null, 200);

  const teamId = form.get("team_id") ?? "";
  const { sub, args } = parseCommand(form.get("text"));
  let text: string;
  let blocks: Block[] | undefined;
  let attachments: SlackMessage["attachments"] | undefined;
  if (sub === "help") text = help();
  else if (sub === "status" || sub === "connect" || sub === "setup" || sub === "repair") {
    const userId = form.get("user_id") ?? "";
    if (
      (sub === "connect" || sub === "setup") &&
      !(await c.env.RL_COMMANDS.limit({ key: `slack:${sub}:${teamId}:${userId}` })).success
    )
      text = "Slow down a little. Try again in a minute.";
    else {
      const gate = await mayManage(c.env, teamId, userId);
      if (gate === "not-installed")
        text = `GitNotify isn't installed in this workspace. Add it again: ${c.env.PUBLIC_URL}/slack/install`;
      else if (gate === "not-allowed")
        text = `\`/gitnotify ${sub}\` needs a Slack workspace admin or owner, or the person who installed GitNotify.`;
      else if (gate === "unknown")
        text = "GitNotify couldn't check your Slack role just now. Try again in a minute.";
      else if (sub === "status") text = await status(c.env, teamId, userId);
      else if (sub === "connect") text = await connect(c.env, teamId, userId);
      else text = await startWork(c.env, sub, teamId, userId, form.get("response_url") ?? "");
    }
  } else if (sub === "link" || sub === "notify" || sub === "forget-me") {
    const userId = form.get("user_id") ?? "";
    if (sub === "link" && !(await c.env.RL_COMMANDS.limit({ key: `slack:link:${teamId}:${userId}` })).success)
      text = "Slow down a little. Try again in a minute.";
    else if ((await workspaceByTeam(c.env.DB, teamId))?.status !== "active")
      text = `GitNotify isn't installed in this workspace. Add it again: ${c.env.PUBLIC_URL}/slack/install`;
    else if (sub === "link") text = await link(c.env, teamId, userId);
    else if (sub === "notify") {
      const how = args[0]?.toLowerCase();
      if (how !== "dm" && how !== "mention" && how !== "off")
        text =
          "Pick how GitNotify reaches you in this workspace: `/gitnotify notify mention`, `/gitnotify notify dm` or `/gitnotify notify off`.";
      else if (!(await setSlackNotify(c.env.DB, teamId, userId, how)))
        text = "You aren't linked in this workspace yet. Run `/gitnotify link` first.";
      else {
        await audit(c.env.DB, `slack:${userId}`, "person.notify", `${teamId}:${how}`);
        text =
          how === "dm"
            ? "Done: GitNotify will *DM you* about your reviews and incidents in this workspace."
            : how === "mention"
              ? "Done: GitNotify will *mention you* in the repository's channel about your reviews and incidents."
              : "Done: GitNotify *won't notify you* in this workspace. The cards still update in the channels.";
      }
    } else {
      text = "Forget you in this workspace?";
      blocks = [
        {
          type: "section",
          text: {
            type: "mrkdwn",
            verbatim: true,
            text: "*Forget you in this workspace?*\nThis removes your GitNotify link here and your notification records. GitNotify won't notify you here until you `/gitnotify link` again.",
          },
        },
        {
          type: "actions",
          elements: [
            {
              type: "button",
              text: { type: "plain_text", text: "Yes, forget me", emoji: true },
              style: "primary",
              action_id: `forget:yes:${userId}`,
              value: `forget:yes:${userId}`,
            },
            {
              type: "button",
              text: { type: "plain_text", text: "Cancel", emoji: true },
              action_id: `forget:no:${userId}`,
              value: `forget:no:${userId}`,
            },
          ],
        },
      ];
    }
  } else if (sub === "digest") {
    const reply = await slackDigestCommand(
      c.env,
      { teamId, userId: form.get("user_id") ?? "", args },
      Date.now(),
    );
    text = reply.text;
    attachments = reply.attachments;
  } else text = `That isn't a GitNotify command.\n\n${help()}`;
  console.log({
    msg: "slack-command",
    team: teamId,
    user: form.get("user_id") ?? "",
    sub,
    outcome: "answered",
  });
  return c.json({
    response_type: "ephemeral",
    text,
    ...(blocks ? { blocks } : {}),
    ...(attachments ? { attachments } : {}),
  });
}

async function connect(env: Env, team: string, userId: string): Promise<string> {
  if (!env.GITHUB_APP_CLIENT_ID || !env.PUBLIC_URL)
    return "GitHub sign-in isn't configured on this GitNotify yet.";
  const nonce = await createLinkSession(env.DB, { platform: "slack", spaceId: team, userId });
  await audit(env.DB, `slack:${userId}`, "connect.start", team);
  return [
    "*Connect GitHub*",
    "Sign in to GitHub and choose repositories. Only repositories you administer and GitNotify is installed on are offered.",
    `<${env.PUBLIC_URL}/slack/connect/${nonce}|Sign in with GitHub>`,
    "The link works once, for 10 minutes, only for you, only for this workspace.",
  ].join("\n");
}

async function startWork(
  env: Env,
  sub: "setup" | "repair",
  teamId: string,
  userId: string,
  responseUrl: string,
): Promise<string> {
  if (sub === "setup") {
    const repos = await slackConnectedRepos(env.DB, teamId);
    if (!repos.length) return "*Nothing to set up*\nConnect repositories first with `/gitnotify connect`.";
    if (repos.every((r) => r.routed))
      return "Every connected repository already has its channels. `/gitnotify repair` fixes anything missing. `/gitnotify connect` adds more repositories.";
    if (repos.length > 50) return "A workspace can follow up to 50 repositories. Disconnecting comes later.";
  }
  const job: SlackSetupJob | SlackRepairJob = {
    type: sub === "setup" ? "slack-setup" : "slack-repair",
    teamId,
    userId,
    responseUrl,
    deliveryId: `slack-${sub}:${teamId}`,
    event: `slack-${sub}`,
    repo: "-",
  };
  await env.NOTIFY.send(job);
  return sub === "setup"
    ? "Creating channels… This message's follow-up arrives when it's done."
    : "Checking GitNotify's channels…";
}

async function link(env: Env, team: string, userId: string): Promise<string> {
  if (!SLACK_USER_ID.test(userId)) return "Slack didn't send a user id GitNotify can use.";
  if (!env.GITHUB_APP_CLIENT_ID || !env.PUBLIC_URL)
    return "GitHub sign-in isn't configured on this GitNotify yet.";
  const nonce = await createLinkSession(
    env.DB,
    { platform: "slack", spaceId: team, userId },
    Date.now(),
    "link",
  );
  return [
    "*Link your GitHub account*",
    "Sign in with GitHub so GitNotify knows which pull requests, reviews and incidents are yours in this workspace.",
    `<${env.PUBLIC_URL}/slack/connect/${nonce}|Sign in with GitHub>`,
    "The link works once, for 10 minutes, only for you. GitNotify reads your GitHub id and login, nothing else, and revokes the token straight away.",
  ].join("\n");
}
