/**
 * Telegram text safety and command parsing. Cards and replies use `parse_mode: "HTML"`, so every text from outside
 * GitNotify goes through `html()` before it is shown.
 */

/** The bot's commands, in the order help lists them. Telegram allows no `-` in commands, hence `forget_me`. */
export const COMMANDS = [
  "connect",
  "setup",
  "status",
  "repair",
  "link",
  "notify",
  "digest",
  "forget_me",
  "help",
] as const;
export type Command = (typeof COMMANDS)[number];

/** Every command is live and listed by setMyCommands. */
export const LIVE_COMMANDS: readonly Command[] = COMMANDS;

/**
 * A command as parsed from a message: `start` is Telegram's own first command (answered with help), `unknown` a
 * command GitNotify doesn't have. `addressed` is true when the command named this bot (`/help@gitnotify_app_bot`).
 */
export type ParsedCommand = { name: Command | "start" | "unknown"; addressed: boolean; args: string[] };

/** The parts of a Telegram message that parseCommand reads. */
export type CommandSource = {
  text?: string;
  entities?: { type: string; offset: number; length: number }[];
};

/**
 * One line, clipped to `max` with `…`, then `&`, `<` and `>` escaped for Telegram's HTML and a word joiner (U+2060)
 * put after every `@`, so text from outside can't become a mention.
 */
export function html(text: string | null | undefined, max = 200): string {
  const line = (text ?? "").replace(/\s+/g, " ").trim();
  const clipped = line.length > max ? line.slice(0, max - 1) + "…" : line;
  return clipped
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll("@", "@⁠");
}

/**
 * The command at the start of a message, or null: no `bot_command` entity at offset 0, or a command addressed to a
 * different bot. Bot usernames compare case-insensitively.
 */
export function parseCommand(message: CommandSource, botUsername: string): ParsedCommand | null {
  const entity = message.entities?.[0];
  if (!message.text || entity?.type !== "bot_command" || entity.offset !== 0) return null;
  const command = message.text.slice(1, entity.length);
  const at = command.indexOf("@");
  const name = (at < 0 ? command : command.slice(0, at)).toLowerCase();
  const target = at < 0 ? undefined : command.slice(at + 1);
  if (target !== undefined && target.toLowerCase() !== botUsername.toLowerCase()) return null;
  return {
    name: name === "start" ? "start" : (COMMANDS.find((command) => command === name) ?? "unknown"),
    addressed: target !== undefined,
    args: message.text.slice(entity.length).trim().split(/\s+/).filter(Boolean),
  };
}
