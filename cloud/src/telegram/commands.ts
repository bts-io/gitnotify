import type { TelegramPerson } from "./people";
import { MAX_TEXT } from "./render";
import type { TelegramGroup, TelegramRoute } from "./store";
import { COMMANDS, type Command, html } from "./text";

const DESCRIPTIONS: Record<Command, string> = {
  connect: "sign in to GitHub and connect repositories you administer",
  setup: "a topic per repository, or this group",
  status: "what GitNotify follows in this group",
  repair: "recreate topics that were deleted",
  link: "link your GitHub account",
  notify: "choose how you are notified: mention, DM or off",
  digest: "a team digest here, or yours by DM",
  forget_me: "remove your link and notification records here",
  help: "this list",
};

export function help(): string {
  return [
    "<b>GitNotify</b>",
    "Live cards for pull requests, CI and deploys, edited in place instead of a stream of messages. GitNotify never reads this group's messages.",
    "",
    ...COMMANDS.map((command) => `/${command}: ${DESCRIPTIONS[command]}`),
  ].join("\n");
}

export function unknown(): string {
  return `That isn't a GitNotify command.\n\n${help()}`;
}

export const WELCOME =
  "<b>GitNotify is here.</b> It posts live cards for pull requests, CI and deploys, and never reads this group's messages. Next, a group admin makes GitNotify an admin with Manage Topics. /help lists the commands.";
export const REFUSAL =
  "GitNotify only works in private groups. This group has a public link, so anyone could read its cards. Remove the public link, then add GitNotify again.";
export const PRIVATE_CHAT = "GitNotify works in groups. Add it to a private group, then run /status there.";

export function status(
  _env: Env,
  group: TelegramGroup,
  repos: { repoId: number; fullName: string; routed: boolean }[],
  routes: TelegramRoute[],
  people: TelegramPerson[],
  senderId: number,
  digests: {
    team?: { threadId: number | null; tz: string; times: string[] };
    personal: number;
    email: "built in" | "pending" | "active" | "paused" | "off";
  },
): string {
  let role: string;
  if (!group.isForum) {
    role = "Topics are off in this group, so cards will go to the group itself.";
  } else if (group.botStatus === "administrator") {
    role = group.canManageTopics
      ? "GitNotify is an admin here and can manage topics, so /setup can make a topic per repository."
      : "GitNotify is an admin here but can't manage topics yet. Give it Manage Topics so /setup can make a topic per repository.";
  } else if (group.botStatus === "unknown") {
    role =
      "GitNotify hasn't reported its role here yet. Make it an admin with Manage Topics so /setup can make a topic per repository.";
  } else {
    role =
      "GitNotify isn't an admin here. Make it an admin with Manage Topics so /setup can make a topic per repository.";
  }
  const me = people.find((p) => p.telegramUserId === senderId);
  const { team, personal, email } = digests;
  const emailLabel = {
    "built in": "built in",
    active: "on",
    pending: "set up, not tested yet (/digest email &lt;address&gt;)",
    paused: "⏸️ paused after failures (test it again with /digest email &lt;address&gt;)",
    off: "off (/digest email)",
  }[email];
  const head = [
    `<b>GitNotify status</b> for ${html(group.title)}`,
    ...(group.addedAt === null ? [] : [`Added on ${new Date(group.addedAt).toISOString().slice(0, 10)}.`]),
    role,
  ];
  const routed = repos
    .filter((r) => r.routed)
    .map((r) => {
      const pair = routes.filter((route) => route.repoId === r.repoId);
      const where = (kind: TelegramRoute["kind"]) =>
        pair.find((route) => route.kind === kind)?.threadId != null ? "in a topic" : "in this group";
      const mark = pair.some((route) => route.needsRepair)
        ? " ⚠️ needs /repair"
        : pair.some((route) => route.paused)
          ? " ⏸️ paused (GitHub access suspended)"
          : "";
      return `• ${html(r.fullName)}: activity ${where("activity")} · deploys ${where("deploys")}${mark}`;
    });
  const connected = repos.filter((r) => !r.routed).map((r) => `• ${html(r.fullName)}`);
  if (!routed.length) head.push("<b>Follows nothing yet.</b> Run /connect, then /setup.");
  const tail = [
    "",
    `<b>People linked:</b> ${people.length} ${me ? `(including you, as ${html(me.githubLogin)}, notified by ${me.notify === "dm" ? "DM" : me.notify})` : "(you aren't linked: /link)"}`,
    `<b>Digests:</b> ${team ? `team digest in ${team.threadId === null ? "this group" : "a topic"} at ${team.times.join(", ")} (${html(team.tz)})` : "no team digest (/digest team)"} · ${personal} personal · email ${emailLabel}`,
  ];
  const total = routed.length + connected.length;
  let shown = total;
  const render = () =>
    [
      ...head,
      ...routed.slice(0, shown),
      ...(shown > routed.length
        ? ["", "<b>Connected, not set up yet</b> (run /setup)", ...connected.slice(0, shown - routed.length)]
        : []),
      ...(shown < total ? [`<i>and ${total - shown} more</i>`] : []),
      ...tail,
    ].join("\n");
  let text = render();
  // Only repositories may be omitted. The people and digest summaries stay visible.
  while (text.length > MAX_TEXT && shown > 0) {
    shown--;
    text = render();
  }
  return text;
}

export const ANONYMOUS =
  "GitNotify can't tell which admin sent this, because it was sent anonymously. Turn off Remain anonymous for a moment, or ask another admin.";
export const UNKNOWN_ROLE =
  "GitNotify couldn't check your role in this group just now. Make GitNotify an admin here, then try again.";
export const DM_SENT = "GitNotify sent you a private message with a one-time GitHub sign-in link.";
export const DM_BLOCKED =
  "GitNotify can only send you the sign-in link privately. Open a chat with GitNotify and press Start, then run /connect here again.";
export const DM_FAILED = "GitNotify couldn't send you a private message just now. Try again in a minute.";
export const START_CONNECT = "You're all set. Go back to your group and run /connect again.";

export function connectDm(title: string | undefined): string {
  return [
    `<b>Connect GitHub to ${html(title)}</b>`,
    "Sign in to GitHub and choose repositories. Only repositories you administer and GitNotify is installed on are offered.",
    "The link works once, for 10 minutes, only for you, only for that group.",
  ].join("\n");
}

export function linkDm(title: string | undefined): string {
  return [
    `<b>Link your GitHub account in ${html(title)}</b>`,
    "Sign in with GitHub so GitNotify knows which pull requests, reviews and incidents are yours in this group.",
    "The link works once, for 10 minutes, only for you. GitNotify reads your GitHub id and login, nothing else, and revokes the token straight away.",
  ].join("\n");
}
export const LINK_BLOCKED =
  "GitNotify can only send you the sign-in link privately. Open a chat with GitNotify and press Start, then run /link here again.";
export const START_LINK = "You're all set. Go back to your group and run /link again.";
export const START_NOTIFY = "You're all set. Go back to your group and run /notify dm again.";
export const NOTIFY_ASK =
  "Pick how GitNotify reaches you in this group: /notify mention, /notify dm or /notify off.";
export const NOT_LINKED = "You aren't linked in this group yet. Run /link first.";
export function notifyDmConfirm(title: string | undefined): string {
  return `GitNotify will send you your reviews and incidents from ${html(title)} here. Run /notify mention in that group to switch back.`;
}
export const DONE_DM =
  "Done: GitNotify will <b>message you privately</b> about your reviews and incidents in this group.";
export const DONE_MENTION =
  "Done: GitNotify will <b>mention you</b> in the repository's topic about your reviews and incidents.";
export const DONE_OFF = "Done: GitNotify <b>won't notify you</b> in this group. The cards still update.";
export const NOTIFY_DM_BLOCKED =
  "GitNotify can't message you privately yet. Open a chat with GitNotify and press Start, then run /notify dm here again.";
export const FORGET_ASK =
  "<b>Forget you in this group?</b>\nThis removes your GitNotify link here and your notification records. GitNotify won't notify you here until you /link again.";
