import { trackRepo } from "../core/store";
import { audit } from "../shared/audit";
import { channelStatus, isSlackResponseUrl, type SlackResult, slackApi } from "./api";
import { channelName, NAME_ATTEMPTS, type SlackRouteKind } from "./names";
import { saveSlackRoute, slackConnectedRepos, slackLayouts, workspaceToken } from "./store";
import { mrkdwn } from "./text";

export type SlackSetupJob = {
  type: "slack-setup";
  teamId: string;
  userId: string;
  responseUrl: string;
  deliveryId: string;
  event: string;
  repo: string;
};
export type SlackRepairJob = Omit<SlackSetupJob, "type"> & { type: "slack-repair" };
type WorkJob = SlackSetupJob | SlackRepairJob;
type Repo = { repoId: number; fullName: string };
const KINDS: SlackRouteKind[] = ["activity", "deploys"];
const column = (kind: SlackRouteKind) => (kind === "activity" ? "activity_channel_id" : "deploys_channel_id");

export async function runSlackSetup(env: Env, job: SlackSetupJob): Promise<void> {
  const token = await workspaceToken(env.DB, job.teamId, env.GITNOTIFY_MASTER_KEY);
  if (!token) return;
  const repos = (await slackConnectedRepos(env.DB, job.teamId)).filter((r) => !r.routed);
  const lines: string[] = [];
  let failed = false;
  for (const repo of repos) {
    try {
      const made = await build(env, job, token, repo);
      lines.push(`✅ ${mrkdwn(repo.fullName)}: <#${made.activity}> · <#${made.deploys}>`);
    } catch (e) {
      if (isRetry(e)) throw e;
      failed = true;
      lines.push(`❌ ${mrkdwn(repo.fullName)}: ${reason(e)}`);
    }
  }
  await audit(
    env.DB,
    `slack:${job.userId}`,
    failed ? "setup.partial" : "setup.done",
    `${job.teamId}:${repos.map((r) => r.repoId).join(",")}`,
  );
  await reply(
    job,
    [
      failed ? "*Setup finished with problems*" : "*GitNotify is set up*",
      ...lines,
      "",
      failed
        ? "Run `/gitnotify setup` again after fixing the problem. What was created is kept."
        : "New pull requests and runs will appear there. `/gitnotify status` shows everything. `/gitnotify repair` fixes anything deleted later.",
    ].join("\n"),
  );
  console.log({
    msg: "slack-setup",
    team: job.teamId,
    outcome: failed ? "partial" : "done",
    repos: repos.length,
  });
}

/** Each created channel id is saved before another Slack call, so a queue retry can resume. */
async function build(
  env: Env,
  job: WorkJob,
  token: string,
  repo: Repo,
): Promise<Record<SlackRouteKind, string>> {
  await env.DB.prepare(`INSERT INTO slack_layouts (team_id, repo_id, created_by, created_at) VALUES (?, ?, ?, ?)
    ON CONFLICT (team_id, repo_id) DO NOTHING`)
    .bind(job.teamId, repo.repoId, job.userId, Date.now())
    .run();
  const row = await env.DB.prepare(
    "SELECT activity_channel_id, deploys_channel_id FROM slack_layouts WHERE team_id = ? AND repo_id = ?",
  )
    .bind(job.teamId, repo.repoId)
    .first<{ activity_channel_id: string | null; deploys_channel_id: string | null }>();
  const out: Record<SlackRouteKind, string> = { activity: "", deploys: "" };
  for (const kind of KINDS) {
    let channel = row?.[column(kind)];
    if (!channel) {
      channel = await createChannel(token, repo.fullName, kind);
      await env.DB.prepare(`UPDATE slack_layouts SET ${column(kind)} = ? WHERE team_id = ? AND repo_id = ?`)
        .bind(channel, job.teamId, repo.repoId)
        .run();
    }
    const invited = await slackApi(token, "conversations.invite", { channel, users: job.userId });
    if (!invited.ok && invited.error !== "already_in_channel") throw refusal(invited);
    try {
      const purpose = await slackApi(token, "conversations.setPurpose", {
        channel,
        purpose: `GitNotify: ${kind === "activity" ? "live pull request cards" : "live CI and deploy cards"} for ${repo.fullName}`,
      });
      if (!purpose.ok)
        console.warn({
          msg: job.type,
          team: job.teamId,
          repo: repo.repoId,
          channel,
          outcome: "purpose-failed",
        });
    } catch (e) {
      if (isRetry(e)) throw e;
      console.warn({
        msg: job.type,
        team: job.teamId,
        repo: repo.repoId,
        channel,
        outcome: "purpose-failed",
      });
    }
    await saveSlackRoute(env.DB, { teamId: job.teamId, repoId: repo.repoId, kind, channelId: channel });
    out[kind] = channel;
  }
  await trackRepo(env.DB, repo);
  await env.DB.prepare(
    "UPDATE slack_routes SET paused = 0, needs_repair = 0 WHERE team_id = ? AND repo_id = ?",
  )
    .bind(job.teamId, repo.repoId)
    .run();
  return out;
}

async function createChannel(token: string, fullName: string, kind: SlackRouteKind): Promise<string> {
  for (let attempt = 1; attempt <= NAME_ATTEMPTS; attempt++) {
    const result = await slackApi(token, "conversations.create", {
      name: channelName(fullName, kind, attempt),
      is_private: true,
    });
    if (result.error === "name_taken") continue;
    if (!result.ok) throw refusal(result);
    const channel = result.channel as { id?: string } | undefined;
    if (!channel?.id) throw new Error("bad_response");
    return channel.id;
  }
  const slug = channelName(fullName, kind).slice(0, -kind.length - 1);
  throw new Error(
    `Slack already has channels named ${slug}-…: rename or delete them, then run /gitnotify setup again.`,
  );
}

export async function runSlackRepair(env: Env, job: SlackRepairJob): Promise<void> {
  const token = await workspaceToken(env.DB, job.teamId, env.GITNOTIFY_MASTER_KEY);
  if (!token) return;
  const layouts = await slackLayouts(env.DB, job.teamId);
  const lines: string[] = [];
  for (const layout of layouts) {
    const changed: { kind: SlackRouteKind; public: boolean }[] = [];
    try {
      for (const kind of KINDS) {
        const channel = kind === "activity" ? layout.activityChannelId : layout.deploysChannelId;
        let wasPublic = false;
        if (channel) {
          const result = await slackApi(token, "conversations.info", { channel });
          if (
            !result.ok &&
            !["channel_not_found", "is_archived", "not_in_channel", "missing_scope"].includes(
              result.error ?? "",
            )
          )
            throw refusal(result);
          const status = channelStatus(result);
          if (status === "private") {
            const routedChannel =
              kind === "activity" ? layout.activityRouteChannelId : layout.deploysRouteChannelId;
            if (routedChannel !== channel) {
              // Resume a build that saved the channel before it could update the route.
              changed.push({ kind, public: false });
            } else {
              await env.DB.prepare(
                "UPDATE slack_routes SET paused = 0, needs_repair = 0 WHERE team_id = ? AND repo_id = ? AND kind = ? AND channel_id = ? AND needs_repair = 1",
              )
                .bind(job.teamId, layout.repoId, kind, channel)
                .run();
            }
            continue;
          }
          // The bot has groups:read, so missing_scope means the channel is public.
          wasPublic = status === "public" || result.error === "missing_scope";
        }
        // Stop routing to the old channel before replacement. It receives no further calls.
        await env.DB.batch([
          env.DB.prepare(
            `UPDATE slack_layouts SET ${column(kind)} = NULL WHERE team_id = ? AND repo_id = ?`,
          ).bind(job.teamId, layout.repoId),
          env.DB.prepare(
            "UPDATE slack_routes SET paused = 1, needs_repair = 1 WHERE team_id = ? AND repo_id = ? AND kind = ?",
          ).bind(job.teamId, layout.repoId, kind),
        ]);
        changed.push({ kind, public: wasPublic });
      }
      if (changed.length) {
        const made = await build(env, job, token, layout);
        for (const item of changed)
          lines.push(
            item.public
              ? `🔧 ${mrkdwn(layout.fullName)}: #${item.kind} was made public, so GitNotify made a new private channel <#${made[item.kind]}>. The old one is left as it is.`
              : `🔧 ${mrkdwn(layout.fullName)}: restored #${item.kind} as <#${made[item.kind]}>`,
          );
      } else lines.push(`✅ ${mrkdwn(layout.fullName)}: fine`);
    } catch (e) {
      if (isRetry(e)) throw e;
      lines.push(`❌ ${mrkdwn(layout.fullName)}: ${reason(e)}`);
    }
  }
  await audit(env.DB, `slack:${job.userId}`, "repair", job.teamId);
  await reply(
    job,
    [
      "*GitNotify repair*",
      ...(layouts.length ? lines : ["Nothing set up by `/gitnotify setup` in this workspace yet."]),
    ].join("\n"),
  );
  console.log({ msg: "slack-repair", team: job.teamId, outcome: "done", repos: layouts.length });
}

const isRetry = (error: unknown) => error instanceof Error && error.name === "RetryLater";
const refusal = (result: SlackResult) =>
  new Error(typeof result.error === "string" ? result.error : "bad_response");
const reason = (error: unknown) =>
  mrkdwn(error instanceof Error ? error.message.slice(0, 200) : "Slack request failed");

async function reply(job: WorkJob, text: string): Promise<void> {
  if (!isSlackResponseUrl(job.responseUrl)) {
    console.warn({ msg: job.type, team: job.teamId, outcome: "bad-response-url" });
    return;
  }
  try {
    await fetch(job.responseUrl, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ response_type: "ephemeral", text }),
    });
  } catch {
    // Deferred replies are best effort. The saved layout is the source of truth.
  }
}
