/**
 * Slack text safety. Slack has no `allowed_mentions`: `<!channel>`, `<@U…>` and links are written with angle
 * brackets, so every text that came from outside GitNotify goes through `mrkdwn()` before it is shown.
 *
 */

/** The subcommands of the one `/gitnotify` command, in the order help lists them. */
export const SUBCOMMANDS = [
  "connect",
  "setup",
  "status",
  "repair",
  "link",
  "notify",
  "digest",
  "forget-me",
  "help",
] as const;
export type Subcommand = (typeof SUBCOMMANDS)[number];
export type ParsedCommand = { sub: Subcommand | "unknown"; args: string[] };

/** One line, clipped to `max`, with `&`, `<` and `>` escaped as Slack asks. */
export function mrkdwn(text: string | null | undefined, max = 200): string {
  const oneLine = (text ?? "").replace(/\s+/g, " ").trim();
  const clipped = oneLine.length <= max ? oneLine : `${oneLine.slice(0, max - 1)}…`;
  return clipped.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

/** The text after `/gitnotify`: an empty text is help, an unrecognised first word is "unknown". */
export function parseCommand(text: string | null | undefined): ParsedCommand {
  const words = (text ?? "").split(/\s+/).filter(Boolean);
  if (words.length === 0) return { sub: "help", args: [] };
  const first = words[0]!.toLowerCase();
  const sub = (SUBCOMMANDS as readonly string[]).includes(first) ? (first as Subcommand) : "unknown";
  return { sub, args: words.slice(1) };
}
