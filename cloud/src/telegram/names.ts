/** Forum topic names and colours for the topics /setup and /repair create. */
export type TelegramRouteKind = "activity" | "deploys";
export const TELEGRAM_ROUTE_KINDS: readonly TelegramRouteKind[] = ["activity", "deploys"];

/** Missing topics pause card delivery until /repair restores the route. */
export const TOPIC_GONE = /TOPIC_ID_INVALID|TOPIC_DELETED|thread not found/i;

/** Telegram's limit on a topic name. */
export const MAX_TOPIC_NAME = 128;

/** createForumTopic accepts only six icon colours: blue for activity, green for deploys. */
export const TOPIC_COLORS: Record<TelegramRouteKind, number> = { activity: 0x6fb9f0, deploys: 0x8eee98 };

/** `<repo> · <kind>` from `owner/repo`, at most 128 characters. Plain text: topic names are never parsed as HTML. */
export function topicName(fullName: string, kind: TelegramRouteKind): string {
  const name =
    fullName
      .slice(fullName.indexOf("/") + 1)
      .replace(/\s+/g, " ")
      .trim() || "repo";
  const suffix = ` · ${kind}`;
  return `${name.length + suffix.length > MAX_TOPIC_NAME ? `${name.slice(0, MAX_TOPIC_NAME - suffix.length - 1)}…` : name}${suffix}`;
}
