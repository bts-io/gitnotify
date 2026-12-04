import { trackRepo } from "../core/store";
import { audit } from "../shared/audit";
import { botUserId, RetryLater, type TelegramResult, telegramApi } from "./api";
import { TELEGRAM_ROUTE_KINDS, type TelegramRouteKind, TOPIC_COLORS, topicName } from "./names";
import { clipLines, MAX_TEXT } from "./render";
import {
  groupByChat,
  refreshBotRights,
  saveTelegramRoute,
  type TelegramGroup,
  telegramConnectedRepos,
  telegramRoutes,
} from "./store";
import { html } from "./text";

export type TelegramSetupJob = {
  type: "telegram-setup";
  chatId: number;
  userId: number;
  messageId: number;
  threadId: number | null;
  deliveryId: string;
  event: string;
  repo: string;
};
export type TelegramRepairJob = Omit<TelegramSetupJob, "type"> & { type: "telegram-repair" };
type WorkJob = TelegramSetupJob | TelegramRepairJob;

export async function runTelegramSetup(env: Env, job: TelegramSetupJob): Promise<void> {
  const group = await readyGroup(env, job.chatId);
  if (!group) return;
  const useTopics = group.isForum && group.canManageTopics;
  const repos = (await telegramConnectedRepos(env.DB, job.chatId)).filter((repo) => !repo.routed);
  const routes = await telegramRoutes(env.DB, job.chatId);
  const lines: string[] = [];
  let failed = false;
  for (const repo of repos) {
    try {
      for (const kind of TELEGRAM_ROUTE_KINDS) {
        if (routes.some((r) => r.repoId === repo.repoId && r.kind === kind)) continue;
        const threadId = useTopics
          ? await createTopic(env.TELEGRAM_BOT_TOKEN, job.chatId, repo.fullName, kind)
          : null;
        // Save each topic before making another call so a queue retry resumes where it stopped.
        await saveTelegramRoute(env.DB, {
          chatId: job.chatId,
          repoId: repo.repoId,
          kind,
          threadId,
          createdBy: job.userId,
        });
      }
      await trackRepo(env.DB, repo);
      lines.push(
        useTopics
          ? `✅ ${html(repo.fullName)}: its own activity and deploys topics`
          : `✅ ${html(repo.fullName)}: cards go to this group`,
      );
    } catch (error) {
      if (error instanceof RetryLater) throw error;
      failed = true;
      lines.push(`❌ ${html(repo.fullName)}: ${reason(error)}`);
    }
  }
  await audit(
    env.DB,
    `telegram:${job.userId}`,
    failed ? "setup.partial" : "setup.done",
    `${job.chatId}:${repos.map((r) => r.repoId).join(",")}`,
  );
  await reply(
    env,
    job,
    [
      failed ? "<b>Setup finished with problems</b>" : "<b>GitNotify is set up</b>",
      ...lines,
      "",
      ...(group.isForum && !useTopics
        ? [
            "Topics are on, but GitNotify can't manage them, so cards go to the group itself. Give GitNotify Manage Topics, then run /repair to move them into topics.",
          ]
        : []),
      failed
        ? "Run /setup again after fixing the problem. What was created is kept."
        : "New pull requests and runs will appear there. /status shows everything. /repair fixes anything deleted later.",
    ].join("\n"),
    repos.length,
  );
  console.log({ msg: job.type, chat: job.chatId, outcome: failed ? "partial" : "done", repos: repos.length });
}

export async function runTelegramRepair(env: Env, job: TelegramRepairJob): Promise<void> {
  const group = await readyGroup(env, job.chatId);
  if (!group) return;
  const useTopics = group.isForum && group.canManageTopics;
  const routes = await telegramRoutes(env.DB, job.chatId);
  const repos = new Map<number, typeof routes>();
  for (const route of routes) {
    const list = repos.get(route.repoId) ?? [];
    list.push(route);
    repos.set(route.repoId, list);
  }
  const lines: string[] = [];
  for (const [repoId, repoRoutes] of repos) {
    const fullName = repoRoutes[0]!.fullName;
    let changed = false;
    try {
      for (const route of repoRoutes) {
        const { kind } = route;
        let threadId = route.threadId;
        let line: string | undefined;
        if (threadId !== null && !group.isForum) {
          threadId = null;
          line = `🔧 ${html(fullName)}: topics are off, so ${kind} cards go to this group`;
        } else if (threadId !== null) {
          const probe = await callTelegram(env.TELEGRAM_BOT_TOKEN, "editForumTopic", {
            chat_id: job.chatId,
            message_thread_id: threadId,
          });
          if (!probe.ok && !probe.description?.includes("TOPIC_NOT_MODIFIED")) {
            if (!/TOPIC_ID_INVALID|TOPIC_DELETED|thread not found/i.test(probe.description ?? ""))
              throw refusal(probe);
            threadId = useTopics
              ? await createTopic(env.TELEGRAM_BOT_TOKEN, job.chatId, fullName, kind)
              : null;
            line = useTopics
              ? `🔧 ${html(fullName)}: restored the ${kind} topic`
              : `🔧 ${html(fullName)}: the ${kind} topic is gone and GitNotify can't manage topics, so ${kind} cards go to this group. Give it Manage Topics, then run /repair again.`;
          }
        } else if (useTopics) {
          threadId = await createTopic(env.TELEGRAM_BOT_TOKEN, job.chatId, fullName, kind);
          line = `🔧 ${html(fullName)}: moved ${kind} cards into a new topic`;
        }
        if (line) {
          await saveTelegramRoute(env.DB, {
            chatId: job.chatId,
            repoId,
            kind,
            threadId,
            createdBy: job.userId,
          });
          lines.push(line);
          changed = true;
        }
        // Repair clears a repair pause only. An installation suspension must stay paused.
        await env.DB.prepare(
          "UPDATE telegram_routes SET paused = 0, needs_repair = 0, updated_at = ? WHERE chat_id = ? AND repo_id = ? AND kind = ? AND needs_repair = 1",
        )
          .bind(Date.now(), job.chatId, repoId, kind)
          .run();
      }
      if (!changed) lines.push(`✅ ${html(fullName)}: fine`);
    } catch (error) {
      if (error instanceof RetryLater) throw error;
      lines.push(`❌ ${html(fullName)}: ${reason(error)}`);
    }
  }
  await audit(env.DB, `telegram:${job.userId}`, "repair", String(job.chatId));
  await reply(
    env,
    job,
    clipLines(
      [
        "<b>GitNotify repair</b>",
        ...(repos.size ? lines : ["Nothing set up by /setup in this group yet."]),
      ].join("\n"),
      MAX_TEXT,
      (omitted) => `<i>and ${omitted} more</i>`,
    ),
    repos.size,
  );
  console.log({ msg: job.type, chat: job.chatId, outcome: "done", repos: repos.size });
}

async function readyGroup(env: Env, chatId: number): Promise<TelegramGroup | undefined> {
  const group = await groupByChat(env.DB, chatId);
  if (group?.status !== "active" || !env.TELEGRAM_BOT_TOKEN) return undefined;
  const userId = botUserId(env.TELEGRAM_BOT_TOKEN);
  if (userId !== undefined) {
    const result = await callTelegram<{
      status: TelegramGroup["botStatus"] | "creator";
      is_member?: boolean;
      can_manage_topics?: boolean;
    }>(env.TELEGRAM_BOT_TOKEN, "getChatMember", { chat_id: chatId, user_id: userId });
    if (result.ok && result.result) {
      const member = result.result;
      group.botStatus =
        member.status === "creator"
          ? "administrator"
          : member.status === "restricted" && member.is_member === false
            ? "left"
            : member.status;
      group.canManageTopics = group.botStatus === "administrator" && member.can_manage_topics === true;
      await refreshBotRights(env.DB, chatId, group.botStatus, group.canManageTopics);
    }
  }
  return group;
}

async function callTelegram<T = unknown>(
  token: string,
  method: string,
  params: Record<string, unknown>,
): Promise<TelegramResult<T>> {
  const result = await telegramApi<T>(token, method, params);
  if (result.error_code === 429) throw new RetryLater(result.parameters?.retry_after ?? 30);
  return result;
}

async function createTopic(
  token: string,
  chatId: number,
  fullName: string,
  kind: TelegramRouteKind,
): Promise<number> {
  const result = await callTelegram<{ message_thread_id: number }>(token, "createForumTopic", {
    chat_id: chatId,
    name: topicName(fullName, kind),
    icon_color: TOPIC_COLORS[kind],
  });
  if (!result.ok) throw refusal(result);
  if (typeof result.result?.message_thread_id !== "number") throw new Error("bad response");
  return result.result.message_thread_id;
}

const refusal = (result: TelegramResult) => new Error(result.description ?? "bad response");
const reason = (error: unknown) =>
  html(error instanceof Error ? error.message : "Telegram request failed", 200);

async function reply(env: Env, job: WorkJob, text: string, repos: number): Promise<void> {
  const result = await callTelegram(env.TELEGRAM_BOT_TOKEN, "sendMessage", {
    chat_id: job.chatId,
    text,
    parse_mode: "HTML",
    link_preview_options: { is_disabled: true },
    reply_parameters: { message_id: job.messageId, allow_sending_without_reply: true },
    ...(job.threadId !== null ? { message_thread_id: job.threadId } : {}),
  });
  if (!result.ok) console.warn({ msg: job.type, chat: job.chatId, outcome: "reply-failed", repos });
}
