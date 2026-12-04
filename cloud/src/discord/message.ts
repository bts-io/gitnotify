/**
 * Discord Components V2 (flags 32768): one container with an accent colour, text displays, a separator and a row of
 * link buttons. With this flag Discord refuses `content` and `embeds`, so a message is only its components.
 * Limits: 40 components per message, 4,000 characters of text across all text displays, 5 buttons per row.
 */

export const IS_COMPONENTS_V2 = 1 << 15;
export const MAX_TEXT = 4000;

export const colours = {
  success: 0x22c55e,
  failure: 0x7f1d1d,
  waiting: 0xf59e0b,
  merged: 0x8b5cf6,
  cancelled: 0x6b7280,
  neutral: 0x94a3b8,
} as const;

export type TextDisplay = { type: 10; content: string };
export type Separator = { type: 14; divider: boolean; spacing: 1 | 2 };
export type LinkButton = { type: 2; style: 5; label: string; url: string };
/** Primary (1) / secondary (2) buttons that call the interactions endpoint. Only on application-sent messages. */
export type ActionButton = { type: 2; style: 1 | 2; label: string; custom_id: string };
export type ActionRow = { type: 1; components: (LinkButton | ActionButton)[] };
export type Container = {
  type: 17;
  accent_color: number;
  components: (TextDisplay | Separator | ActionRow)[];
};

export type DiscordMessage = {
  flags: typeof IS_COMPONENTS_V2;
  // Always empty: titles and commit messages are written by anyone with push access, and nothing may ping.
  allowed_mentions: { parse: []; users?: string[] };
  components: [Container];
};

export type Card = {
  accent: number;
  /** Plain heading, written by us (emoji, number): not escaped. */
  heading: string;
  /** Markdown lines; anything from GitHub in them must already be escaped with `md()`. */
  lines: string[];
  /** Further Markdown blocks (a timeline, a job list), each after a divider. */
  sections?: string[];
  /** Small grey footer, e.g. the repository. */
  footer?: string;
  buttons: { label: string; url: string }[];
  /** Interactive buttons (incident ownership), in their own row above the links. */
  actions?: { label: string; customId: string; primary?: boolean }[];
};

export function message(card: Card): DiscordMessage {
  const text = [`### ${card.heading}`, ...card.lines].join("\n");
  const components: Container["components"] = [{ type: 10, content: clip(text, 1200) }];
  // Leave room for the header and footer inside Discord's 4,000 characters across all text displays.
  const budget = Math.floor((MAX_TEXT - 1400) / Math.max(1, card.sections?.length ?? 1));
  for (const section of card.sections ?? []) {
    components.push({ type: 14, divider: true, spacing: 1 });
    components.push({ type: 10, content: clipLines(section, budget) });
  }
  if (card.footer) components.push({ type: 10, content: `-# ${card.footer}` });
  const buttons = card.buttons.filter((b) => isHttps(b.url)).slice(0, 5);
  const actions = (card.actions ?? []).filter((a) => a.customId.length <= 100).slice(0, 5);
  if (buttons.length > 0 || actions.length > 0) components.push({ type: 14, divider: true, spacing: 1 });
  if (actions.length > 0) {
    components.push({
      type: 1,
      components: actions.map((a) => ({
        type: 2,
        style: a.primary ? 1 : 2,
        label: clip(a.label, 80),
        custom_id: a.customId,
      })),
    });
  }
  if (buttons.length > 0) {
    components.push({
      type: 1,
      components: buttons.map((b) => ({ type: 2, style: 5, label: clip(b.label, 80), url: b.url })),
    });
  }
  return {
    flags: IS_COMPONENTS_V2,
    allowed_mentions: { parse: [] },
    components: [{ type: 17, accent_color: card.accent, components }],
  };
}

/**
 * Text from GitHub, made safe to place inside our Markdown: one line, clipped, with every Markdown and mention
 * character escaped, so a title cannot inject a masked link, a heading or `<@id>` formatting.
 */
export function md(text: string | null | undefined, max = 200): string {
  const oneLine = (text ?? "").replace(/\s+/g, " ").trim();
  return clip(oneLine, max).replace(/[\\*_~`|>#[\]()<:@-]/g, "\\$&");
}

/** The first non-empty line of a multi-line text (a commit message or a review body), made safe with `md()`. */
export function firstLine(text: string | null | undefined, max = 200): string {
  const line = (text ?? "").split(/\r?\n/).find((l) => l.trim() !== "") ?? "";
  return md(line, max);
}

/** Inline code for a branch name; backticks cannot be escaped inside code spans, so they are dropped. */
export function code(text: string, max = 100): string {
  return `\`${clip(text.replace(/`/g, ""), max)}\``;
}

/** Clips at a line boundary, so a cut never leaves half a timestamp or an open code span. */
function clipLines(text: string, max: number): string {
  if (text.length <= max) return text;
  const lines = text.split("\n");
  while (lines.length > 1 && lines.join("\n").length > max - 20) lines.pop();
  return `${clip(lines.join("\n"), max - 20)}\n-# …`;
}

export function clip(text: string, max: number): string {
  return text.length <= max ? text : `${text.slice(0, max - 1)}…`;
}

function isHttps(url: string): boolean {
  try {
    return new URL(url).protocol === "https:";
  } catch {
    return false;
  }
}

/** Every text display's content, for asserting the 4,000 character budget in tests. */
export function textLength(msg: DiscordMessage): number {
  let n = 0;
  for (const c of msg.components[0].components) if (c.type === 10) n += c.content.length;
  return n;
}
