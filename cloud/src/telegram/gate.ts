import { telegramApi } from "./api";

export async function mayManageGroup(
  env: Env,
  chatId: number,
  userId: number,
): Promise<"ok" | "not-allowed" | "unknown"> {
  if (!env.TELEGRAM_BOT_TOKEN) return "unknown";
  const member = await telegramApi<{ status: string }>(env.TELEGRAM_BOT_TOKEN, "getChatMember", {
    chat_id: chatId,
    user_id: userId,
  });
  if (!member.ok) return "unknown";
  return member.result?.status === "creator" || member.result?.status === "administrator"
    ? "ok"
    : "not-allowed";
}
