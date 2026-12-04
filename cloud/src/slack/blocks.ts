import type { SlackAction } from "./intents";

/**
 * Slack Block Kit cards: a section with the heading and facts, further sections after dividers, a context footer and
 * an actions block of link buttons. Every mrkdwn text object is `verbatim`, so Slack never turns plain text into
 * mentions or links.
 */

/** Slack's limits: blocks per message, characters in a section's text, characters in a button label. */
export const MAX_BLOCKS = 50;
export const MAX_SECTION_TEXT = 3000;
export const MAX_BUTTON_LABEL = 75;
/** The heading section is kept short, like Discord's header text display. */
export const MAX_HEADER_TEXT = 1200;

export type MrkdwnText = { type: "mrkdwn"; text: string; verbatim: true };
export type PlainText = { type: "plain_text"; text: string; emoji: true };
export type SectionBlock = { type: "section"; text: MrkdwnText };
export type DividerBlock = { type: "divider" };
export type ContextBlock = { type: "context"; elements: MrkdwnText[] };
export type LinkButton = { type: "button"; text: PlainText; url: string; action_id: string };
export type ActionButton = {
  type: "button";
  text: PlainText;
  action_id: string;
  value: string;
  style?: "primary";
  url?: never;
};
export type ActionsBlock = { type: "actions"; elements: (LinkButton | ActionButton)[] };
export type Block = SectionBlock | DividerBlock | ContextBlock | ActionsBlock;

/**
 * What chat.postMessage and chat.update carry besides the channel (and ts): one attachment holding the blocks and
 * a plain fallback for notifications. Its `color` draws the status bar Discord shows as the container's accent.
 */
export type SlackMessage = { attachments: [{ color: string; blocks: Block[]; fallback: string }] };

/** The status colours of Discord's cards (`src/discord/message.ts` `colours`), as Slack's hex strings. */
export const COLOURS = {
  success: "#22c55e",
  failure: "#7f1d1d",
  waiting: "#f59e0b",
  merged: "#8b5cf6",
  cancelled: "#6b7280",
  neutral: "#94a3b8",
} as const;

export type SlackCard = {
  /** One of COLOURS: the attachment's bar. */
  color: string;
  /** Written by us (emoji, number) around text already escaped with `mrkdwn()` or `code()`. Shown in bold. */
  heading: string;
  /** mrkdwn lines under the heading, in the same section (status, incident). Escaped already. */
  lines: string[];
  /** Small grey lines (who, branches, sizes, reviewers, run number, commit): one context element each, max 10. */
  context?: string[];
  /** Further mrkdwn blocks (a timeline, a job list), each after a divider. */
  sections?: string[];
  /** Small grey footer, e.g. the repository (escaped). */
  footer?: string;
  buttons: { label: string; url: string }[];
  actions?: SlackAction[];
};

export function card(c: SlackCard): SlackMessage {
  const blocks: Block[] = [
    { type: "section", text: text(clip([`*${c.heading}*`, ...c.lines].join("\n"), MAX_HEADER_TEXT)) },
  ];
  const context = (c.context ?? []).filter((line) => line.trim()).slice(0, 10);
  if (context.length)
    blocks.push({ type: "context", elements: context.map((line) => text(clip(line, MAX_SECTION_TEXT))) });
  const buttons = c.buttons.filter((b) => b.url.length <= 3000 && isHttps(b.url)).slice(0, 5);
  const actions = (c.actions ?? []).filter((a) => a.actionId.length <= 255).slice(0, 5);
  // Each section needs a divider too. Reserve the footer and link actions before spending the budget.
  for (const section of c.sections ?? []) {
    if (!section.trim()) continue;
    if (blocks.length + 2 + 1 + (buttons.length ? 1 : 0) + (actions.length ? 1 : 0) > MAX_BLOCKS) break;
    blocks.push({ type: "divider" });
    blocks.push({ type: "section", text: text(clipLines(section, MAX_SECTION_TEXT)) });
  }
  if (c.footer?.trim()) blocks.push({ type: "context", elements: [text(clip(c.footer, MAX_SECTION_TEXT))] });
  if (buttons.length)
    blocks.push({
      type: "actions",
      elements: buttons.map((b, i) => ({
        type: "button",
        text: { type: "plain_text", text: clip(b.label, MAX_BUTTON_LABEL), emoji: true },
        url: b.url,
        action_id: `link-${i}`,
      })),
    });
  if (actions.length)
    blocks.push({
      type: "actions",
      elements: actions.map((a) => ({
        type: "button",
        text: { type: "plain_text", text: clip(a.label, MAX_BUTTON_LABEL), emoji: true },
        action_id: a.actionId,
        value: a.actionId,
        ...(a.primary ? { style: "primary" as const } : {}),
      })),
    });
  return { attachments: [{ color: c.color, blocks, fallback: clip(c.heading.replace(/`/g, ""), 300) }] };
}

/** Inline code for a branch or sha: backticks dropped (they can't be escaped in a code span), `&<>` escaped. */
export function code(text: string, max = 100): string {
  const clipped = clip(text.replace(/`/g, ""), max);
  return `\`${clipped.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")}\``;
}

/** A time as Slack's date token, shown in the reader's own time zone, with a UTC fallback. */
export function when(ms: number): string {
  const fallback = `${new Date(ms).toISOString().slice(0, 16).replace("T", " ")} UTC`;
  return `<!date^${Math.floor(ms / 1000)}^{date_short_pretty} at {time}|${fallback}>`;
}

function text(value: string): MrkdwnText {
  return { type: "mrkdwn", text: value, verbatim: true };
}

/** Clips at a line boundary, as Discord does, and marks the omitted lines. */
export function clipLines(text: string, max: number): string {
  if (text.length <= max) return text;
  const lines = text.split("\n");
  while (lines.length > 1 && lines.join("\n").length > max - 20) lines.pop();
  return `${clip(lines.join("\n"), max - 20)}\n_…_`;
}

export function clip(text: string, max: number): string {
  if (text.length <= max) return text;
  // Escaped GitHub text can expand. Do not leave a cut entity at the end of a block.
  return `${text.slice(0, max - 1).replace(/&[^;\s&]*$/, "")}…`;
}

function isHttps(url: string): boolean {
  try {
    return new URL(url).protocol === "https:";
  } catch {
    return false;
  }
}
