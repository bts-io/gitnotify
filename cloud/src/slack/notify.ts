import type { Intent } from "../core/types";
import { RetryLater, slackApi } from "./api";
import type { SlackMessage } from "./blocks";
import type { SlackSendResult } from "./deliver";
import { renderSlackIntent } from "./intents";
import { SLACK_USER_ID, slackPeopleIn, slackPersonFor } from "./people";
import { slackRoutesForRepo, workspaceToken } from "./store";

type Log = Record<string, unknown>;

export async function deliverSlackIntent(env: Env, intent: Intent, log: Log): Promise<SlackSendResult> {
  const routes = await slackRoutesForRepo(env.DB, intent.repo.id);
  const teams = [...new Set(routes.map((r) => r.teamId))];
  const results: SlackSendResult[] = [];
  for (const team of teams) {
    const person = await slackPersonFor(env.DB, team, intent.to);
    if (!person || person.notify === "off") continue;
    const how = person.notify;
    const target = `slack-${how === "dm" ? "dm" : "mention"}:${team}:${person.slackUserId}`;
    const entry = { ...log, intent: intent.kind, team, how };
    if (
      await env.DB.prepare("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
        .bind(intent.key, target)
        .first()
    ) {
      console.log({ ...entry, outcome: "already-sent" });
      continue;
    }
    const token = await workspaceToken(env.DB, team, env.GITNOTIFY_MASTER_KEY);
    let result: SlackSendResult;
    if (!token) result = { outcome: "drop", status: 0, reason: "no-token" };
    else {
      const people = (await slackPeopleIn(env.DB, team)).map((p) => p.githubLogin);
      const body = renderSlackIntent(intent, { interactive: true, people });
      try {
        let channel: string | undefined;
        let error: string | undefined;
        if (how === "dm") {
          const opened = await slackApi(
            token,
            "conversations.open",
            { users: person.slackUserId },
            { maxWait: 0 },
          );
          const dm = opened.channel as { id?: string } | undefined;
          if (opened.ok && typeof dm?.id === "string" && dm.id) channel = dm.id;
          else error = opened.error ?? "bad_response";
        } else {
          const kind = intent.kind.startsWith("review") ? "activity" : "deploys";
          channel = (
            routes.find((r) => r.teamId === team && r.kind === kind) ?? routes.find((r) => r.teamId === team)
          )?.channelId;
        }
        if (!channel) result = { outcome: "drop", status: 0, reason: error ?? "no-route" };
        else {
          const message: SlackMessage & { text?: string } =
            how === "dm" ? body : slackMention(body, person.slackUserId);
          const posted = await slackApi(
            token,
            "chat.postMessage",
            {
              channel,
              ...(message.text !== undefined ? { text: message.text } : {}),
              attachments: JSON.stringify(message.attachments),
              unfurl_links: false,
              unfurl_media: false,
              link_names: false,
            },
            { maxWait: 0 },
          );
          result = posted.ok
            ? { outcome: "sent", status: 200 }
            : { outcome: "drop", status: 0, reason: posted.error ?? "bad_response" };
        }
      } catch (e) {
        if (!(e instanceof RetryLater)) throw e;
        result = { outcome: "retry", status: e.after === 30 ? 503 : 429, after: e.after };
      }
    }
    if (result.outcome === "sent")
      await env.DB.prepare(
        "INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
      )
        .bind(intent.key, target, Date.now())
        .run();
    console.log({
      ...entry,
      outcome: result.outcome,
      ...(result.outcome === "drop" ? { error: result.reason } : {}),
    });
    results.push(result);
  }
  const retries = results.filter(
    (r): r is Extract<SlackSendResult, { outcome: "retry" }> => r.outcome === "retry",
  );
  if (retries.length)
    return {
      outcome: "retry",
      status: retries[0]!.status,
      after: Math.max(...retries.map((r) => r.after ?? 0)),
    };
  return results.find((r) => r.outcome === "sent") ?? results[0] ?? { outcome: "sent", status: 0 };
}

export function slackMention(message: SlackMessage, userId: string): SlackMessage & { text?: string } {
  return SLACK_USER_ID.test(userId) ? { ...message, text: `<@${userId}>` } : message;
}
