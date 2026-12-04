import { loadEntity } from "../core/store";
import { RetryLater, slackApi } from "./api";
import type { SlackMessage } from "./blocks";
import { slackPeopleIn } from "./people";
import { renderSlackPr, renderSlackRun } from "./render";
import {
  forgetSlackMessage,
  markSlackRouteForRepair,
  saveSlackMessage,
  slackMessageFor,
  slackRoutesForRepo,
  workspaceToken,
} from "./store";

/** Latest-state delivery, scoped to one workspace and paced by its Durable Object. */
type Log = Record<string, unknown>;

export type SlackSendResult =
  | { outcome: "sent"; status: number }
  | { outcome: "retry"; status: number; after?: number }
  | { outcome: "drop"; status: number; reason: string };

const BROKEN_CHANNEL = new Set(["channel_not_found", "not_in_channel", "is_archived"]);

export async function deliverToWorkspace(
  env: Env,
  teamId: string,
  entity: string,
  repoId: number,
  log: Log,
): Promise<SlackSendResult> {
  const loaded = await loadEntity(env.DB, entity);
  if (!loaded) return { outcome: "sent", status: 0 };
  const state = loaded.state;
  const kind = state.kind === "pr" ? "activity" : "deploys";
  const routes = (await slackRoutesForRepo(env.DB, repoId)).filter(
    (r) => r.teamId === teamId && r.kind === kind,
  );
  if (!routes.length) return { outcome: "sent", status: 0 };
  const token = await workspaceToken(env.DB, teamId, env.GITNOTIFY_MASTER_KEY);
  if (!token) {
    console.warn({ ...log, team: teamId, outcome: "drop", error: "no-token" });
    return { outcome: "drop", status: 0, reason: "no-token" };
  }
  const body: SlackMessage | undefined =
    state.kind === "pr"
      ? renderSlackPr(state)
      : renderSlackRun(state, {
          interactive: true,
          people: (await slackPeopleIn(env.DB, teamId)).map((p) => p.githubLogin),
        });
  const results: SlackSendResult[] = [];
  for (const route of routes) {
    const channel = route.channelId;
    let action: "post" | "edit" | "delete" = body ? "post" : "delete";
    let result: SlackSendResult;
    let hidden: "hidden" | "hidden-removed" | undefined;
    try {
      const existing = await slackMessageFor(env.DB, teamId, entity, channel);
      if (!body) {
        if (!existing) {
          result = { outcome: "sent", status: 0 };
          hidden = "hidden";
        } else {
          const deleted = await slackApi(token, "chat.delete", { channel, ts: existing }, { maxWait: 0 });
          if (deleted.ok || deleted.error === "message_not_found") {
            await forgetSlackMessage(env.DB, teamId, entity, channel);
            result = { outcome: "sent", status: 0 };
            hidden = "hidden-removed";
          } else result = { outcome: "drop", status: 0, reason: deleted.error ?? "bad_response" };
        }
      } else {
        const args = {
          channel,
          attachments: JSON.stringify(body.attachments),
          link_names: false,
        };
        let needsPost = !existing;
        result = { outcome: "sent", status: 0 };
        if (existing) {
          action = "edit";
          const edited = await slackApi(token, "chat.update", { ...args, ts: existing }, { maxWait: 0 });
          if (edited.ok) {
            await saveSlackMessage(env.DB, { teamId, entity, channelId: channel, ts: existing });
          } else if (edited.error === "message_not_found") {
            await forgetSlackMessage(env.DB, teamId, entity, channel);
            needsPost = true;
          } else result = { outcome: "drop", status: 0, reason: edited.error ?? "bad_response" };
        }
        if (needsPost) {
          action = "post";
          const posted = await slackApi(
            token,
            "chat.postMessage",
            { ...args, unfurl_links: false, unfurl_media: false },
            { maxWait: 0 },
          );
          if (posted.ok && typeof posted.ts === "string" && posted.ts) {
            await saveSlackMessage(env.DB, { teamId, entity, channelId: channel, ts: posted.ts });
          } else result = { outcome: "drop", status: 0, reason: posted.error ?? "bad_response" };
        }
      }
    } catch (e) {
      if (!(e instanceof RetryLater)) throw e;
      result = { outcome: "retry", status: 0, after: e.after };
    }
    if (result.outcome === "drop" && BROKEN_CHANNEL.has(result.reason))
      await markSlackRouteForRepair(env.DB, teamId, channel);
    console.log({
      ...log,
      team: teamId,
      action,
      outcome: hidden ?? result.outcome,
      ...(result.outcome === "drop" ? { error: result.reason } : {}),
      ...(result.outcome === "retry" ? { after: result.after } : {}),
    });
    results.push(result);
  }
  return fold(results);
}

/** A changed entity schedules one latest-state delivery per following workspace. */
export async function slackFanOut(env: Env, entity: string, repoId: number): Promise<number> {
  const teams = [...new Set((await slackRoutesForRepo(env.DB, repoId)).map((r) => r.teamId))];
  for (const team of teams)
    await env.SLACK_WORKSPACE_DO.get(env.SLACK_WORKSPACE_DO.idFromName(team)).sync(team, entity, repoId);
  return teams.length;
}

/** Any retry wins, with the longest wait. Otherwise a send wins, then the first drop. */
function fold(results: SlackSendResult[]): SlackSendResult {
  const retries = results.filter(
    (r): r is Extract<SlackSendResult, { outcome: "retry" }> => r.outcome === "retry",
  );
  if (retries.length) {
    const after = Math.max(...retries.map((r) => r.after ?? 0));
    return { outcome: "retry", status: retries[0]!.status, ...(after > 0 ? { after } : {}) };
  }
  return results.find((r) => r.outcome === "sent") ?? results[0] ?? { outcome: "sent", status: 0 };
}
