import { html } from "./text";

/**
 * Telegram cards: one HTML message (`parse_mode: "HTML"`) with an inline keyboard. The heading and status lines come
 * first, further sections (a timeline, a job list) follow after a blank line, the repository closes it in italics.
 * Every text from GitHub goes through `html()` before it is placed here.
 */

/** Telegram's limit on a message's text. The whole HTML string is kept within it (tags only make it longer). */
export const MAX_TEXT = 4096;
/** The heading part (heading and status lines) is kept short, like Discord's header text display. */
export const MAX_HEAD = 1200;
/** Telegram's limit on a callback button's data, in bytes. */
export const MAX_CALLBACK_BYTES = 64;

export type UrlButton = { text: string; url: string };
export type CallbackButton = { text: string; callback_data: string };
export type InlineButton = UrlButton | CallbackButton;

/** What sendMessage and editMessageText carry besides the chat, topic and message id. */
export type TelegramMessage = { text: string; reply_markup?: { inline_keyboard: InlineButton[][] } };

export type TelegramCard = {
  /** Written by us (emoji, number) around text already escaped with `html()` or `code()`. Shown in bold. */
  heading: string;
  /** HTML lines under the heading (status, people, branches, incident). Escaped already. */
  lines: string[];
  /** Further blocks of HTML lines, each after a blank line. */
  sections?: string[];
  /** The repository (escaped), shown in italics at the end. */
  footer?: string;
  /** Link buttons, one row. https only. */
  buttons: { label: string; url: string }[];
  /** Callback buttons (ownership, T4). Each `data` must fit in 64 bytes. */
  actions?: { label: string; data: string }[];
};

export function card(c: TelegramCard): TelegramMessage {
  const head = clipLines([`<b>${c.heading}</b>`, ...c.lines].join("\n"), MAX_HEAD);
  const footer = c.footer?.trim() ? `<i>${c.footer}</i>` : "";
  let text = head;
  for (const section of c.sections ?? []) {
    if (!section.trim()) continue;
    const room = MAX_TEXT - (text.length + (footer ? 2 + footer.length : 0) + 2);
    if (room < 40) break;
    text += `\n\n${clipLines(section, room)}`;
  }
  if (footer) text += `\n\n${footer}`;

  const inline_keyboard: InlineButton[][] = [];
  const links = c.buttons.filter((b) => isHttps(b.url)).slice(0, 5);
  if (links.length) inline_keyboard.push(links.map((b) => ({ text: b.label, url: b.url })));
  const actions = (c.actions ?? [])
    .filter((a) => callbackFits(a.data))
    .slice(0, 5)
    .map((a) => ({ text: a.label, callback_data: a.data }));
  if (actions.length) inline_keyboard.push(actions.slice(0, 1));
  for (let i = 1; i < actions.length; i += 2) inline_keyboard.push(actions.slice(i, i + 2));
  return { text, ...(inline_keyboard.length ? { reply_markup: { inline_keyboard } } : {}) };
}

/** Inline code for a branch or sha, escaped with `html()`. */
export function code(text: string, max = 100): string {
  return `<code>${html(text, max)}</code>`;
}

/** A time as Telegram's relative date entity, with a UTC fallback for clients that don't know it. */
export function when(ms: number): string {
  const utc = new Date(ms).toISOString().slice(0, 16).replace("T", " ");
  return `<tg-time unix="${Math.floor(ms / 1000)}" format="r">${utc} UTC</tg-time>`;
}

/** Keeps whole lines and an overflow marker. A custom marker counts omitted nonempty lines. */
export function clipLines(text: string, max: number, overflow?: (omitted: number) => string): string {
  if (text.length <= max) return text;
  const lines = text.split("\n");
  let omitted = 0;
  let marker = overflow?.(omitted) ?? "<i>…</i>";
  while (lines.length && lines.join("\n").length + 1 + marker.length > max) {
    if (lines.pop()?.trim()) omitted++;
    marker = overflow?.(omitted) ?? "<i>…</i>";
  }
  return lines.length ? `${lines.join("\n")}\n${marker}` : marker;
}

/** True when `data` is 1 to 64 bytes in UTF-8, as callback_data must be. */
export function callbackFits(data: string): boolean {
  const bytes = new TextEncoder().encode(data).length;
  return bytes > 0 && bytes <= MAX_CALLBACK_BYTES;
}

function isHttps(url: string): boolean {
  try {
    return new URL(url).protocol === "https:";
  } catch {
    return false;
  }
}

/** Re-exported so render.ts has one import for its text helpers. */
export { html };
