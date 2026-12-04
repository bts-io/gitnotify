import type { FactJob, IntentJob, Job } from "../queue";
import { audit } from "../shared/audit";
import { changeIncidentOwner, incidentById, ownershipFollowUps, parseOwnershipId } from "../shared/ownership";
import { telegramApi } from "./api";
import { forgetTelegramPerson, type TelegramPerson, telegramPersonByUser, telegramPersonFor } from "./people";
import { telegramRoutesForRepo } from "./store";

export type TelegramCallbackQuery = {
  id: string;
  from: { id: number };
  message?: {
    message_id: number;
    chat: { id: number; type: "private" | "group" | "supergroup" | "channel" };
  };
  chat_instance: string;
  data?: string;
};

/** A button press is answered privately through the webhook response. */
export async function handleTelegramCallback(env: Env, query: TelegramCallbackQuery) {
  const chat = query.message?.chat.id;
  const user = query.from.id;
  let action = "unknown";
  let incident: number | undefined;
  const log = (outcome: string) => ({ msg: "telegram-callback", chat, user, action, incident, outcome });
  if (!/^[0-9]{1,30}$/.test(query.id)) {
    console.warn(log("bad-callback"));
    return null;
  }
  const answer = (text = "", outcome = "replied") => {
    console.log(log(outcome));
    return {
      method: "answerCallbackQuery" as const,
      callback_query_id: query.id,
      ...(text ? { text: text.slice(0, 200) } : {}),
    };
  };
  const message = query.message;
  if (!message) return answer("", "inaccessible");
  if (!query.data) return answer("This button isn't recognised.", "unknown-button");

  const forget = /^forget:(yes|no):(\d+)$/.exec(query.data);
  if (forget) {
    action = "forget";
    if (String(user) !== forget[2])
      return answer("Only the person who ran /forget_me can answer this.", "not-allowed");
    let text = "Nothing removed.";
    if (forget[1] === "yes") {
      const { linked, records } = await forgetTelegramPerson(env.DB, message.chat.id, user);
      text =
        linked + records
          ? `Done: your GitNotify link in this group${linked ? "" : " (none existed)"} and ${records} notification record(s) are gone. GitNotify won't notify you here unless you link again.`
          : "Nothing to forget: GitNotify holds no link or notification records for you in this group.";
    }
    const edited = await telegramApi(env.TELEGRAM_BOT_TOKEN, "editMessageText", {
      chat_id: message.chat.id,
      message_id: message.message_id,
      text,
      parse_mode: "HTML",
    });
    if (!edited.ok) console.warn(log("edit-failed"));
    return answer("", forget[1] === "yes" ? "forgotten" : "cancelled");
  }

  const parsed = parseOwnershipId(query.data);
  if (!parsed) return answer("This button isn't recognised.", "unknown-button");
  action = parsed.action;
  incident = parsed.id;
  const row = await incidentById(env.DB, parsed.id);
  const resolved = "This incident is already resolved, so there's nothing to own.";
  if (row?.status !== "open") return answer(resolved, "not-open");
  const routes = await telegramRoutesForRepo(env.DB, row.repo_id);
  const privatePress = message.chat.type === "private";
  const chats = privatePress ? [...new Set(routes.map((r) => r.chatId))] : [message.chat.id];
  let clicker: TelegramPerson | undefined;
  let target: TelegramPerson | undefined;
  let group: number | undefined;
  let presserLinked = false;
  for (const chatId of chats) {
    const person = await telegramPersonByUser(env.DB, chatId, user);
    if (!person) continue;
    presserLinked = true;
    const recipient =
      parsed.action === "give" ? await telegramPersonFor(env.DB, chatId, { login: parsed.to }) : person;
    // A private hand-over needs a following group where both people are linked.
    if (privatePress && !recipient) continue;
    clicker = person;
    target = recipient;
    group = chatId;
    break;
  }
  if (!presserLinked)
    return answer(
      "Only people linked to GitNotify in this group can change who owns an incident.",
      "not-allowed",
    );
  if (group !== undefined && !routes.some((r) => r.chatId === group))
    return answer("This group doesn't follow that repository.", "not-following");
  if (!clicker || !target) return answer("That person isn't linked in this group.", "target-not-linked");

  const newOwner = target.githubLogin;
  const fresh = await changeIncidentOwner(env.DB, row, newOwner);
  if (!fresh) return answer(resolved, "not-open");
  await audit(env.DB, `telegram:${user}`, "incident.owner", `${row.id}:${newOwner}`);
  const interaction = `telegram:${query.id}`;
  const out = ownershipFollowUps(fresh, { interaction, clicker: clicker.githubLogin, newOwner });
  const tag = { deliveryId: `own:${interaction}`, event: "interaction", repo: fresh.repo };
  const jobs: Job[] = [
    ...out.facts.map((f): FactJob => ({ ...tag, type: "fact", ...f })),
    ...out.intents.map((intent): IntentJob => ({ ...tag, type: "intent", intent })),
  ];
  try {
    await env.NOTIFY.sendBatch(jobs.map((body) => ({ body, contentType: "json" as const })));
  } catch {
    console.error(log("enqueue-failed"));
  }
  const what = row.kind === "ci" ? `CI on ${row.scope}` : (row.label ?? `the ${row.scope} deploy`);
  return answer(
    newOwner === clicker.githubLogin
      ? `🔧 You own ${what} now. The cards will update in a moment.`
      : `👉 Handed ${what} to ${newOwner}. They'll hear about it if they're linked here.`,
    "owner-changed",
  );
}
