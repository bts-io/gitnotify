import { audit } from "../shared/audit";
import { digestCommand } from "./digest";
import { builtInEmail } from "./email";
import { colours, type DiscordMessage, md, message } from "./message";
import { type RepairJob, startAccess, startSetup } from "./setup";
import { connectedRepos, createLinkSession, type Notify, peopleIn, setNotify } from "./store";

/**
 * GitNotify's slash commands: definitions (registered through the admin API) and handlers. Every reply is private
 * (ephemeral) and scoped to the server it was run in. Commands for later phases (/setup, /github connect, /link) are
 * added with those phases, so nobody sees a command that doesn't work yet.
 */

export const MANAGE_GUILD = 1n << 5n;
const ADMINISTRATOR = 1n << 3n;
const EPHEMERAL = 1 << 6;

const GUILD_ONLY = { contexts: [0], integration_types: [0] };

export const COMMANDS = [
  {
    name: "gitnotify",
    description: "GitNotify in this server",
    type: 1,
    ...GUILD_ONLY,
    options: [
      {
        type: 1,
        name: "status",
        description: "What this server follows, who is linked, and the bot's permissions (Manage Server)",
      },
      { type: 1, name: "help", description: "What GitNotify does and how to use it" },
      {
        type: 1,
        name: "repair",
        description: "Recreate or put back channels and webhooks GitNotify set up (Manage Server)",
      },
      {
        type: 1,
        name: "access",
        description: "Change which roles can see the channels GitNotify set up (Manage Server)",
      },
      {
        type: 1,
        name: "people",
        description: "Who is linked in this server and how each is notified (Manage Server)",
      },
    ],
  },
  {
    name: "setup",
    description: "Create private channels for connected repositories (Manage Server)",
    type: 1,
    ...GUILD_ONLY,
    default_member_permissions: String(1 << 5),
  },
  {
    name: "github",
    description: "Connect GitHub to this server",
    type: 1,
    ...GUILD_ONLY,
    default_member_permissions: String(1 << 5),
    options: [
      {
        type: 1,
        name: "connect",
        description: "Sign in to GitHub and choose repositories you administer (Manage Server)",
      },
    ],
  },
  {
    name: "link",
    description: "Link your GitHub account in this server (sign in with GitHub)",
    type: 1,
    ...GUILD_ONLY,
  },
  {
    name: "notify",
    description: "How GitNotify reaches you in this server",
    type: 1,
    ...GUILD_ONLY,
    options: [
      {
        type: 3,
        name: "how",
        description: "A mention in the repository's channel, a DM, or nothing",
        required: true,
        choices: [
          { name: "mention me in the channel", value: "mention" },
          { name: "DM me", value: "dm" },
          { name: "don't notify me", value: "off" },
        ],
      },
    ],
  },
  {
    name: "digest",
    description: "A scheduled summary of what needs attention",
    type: 1,
    ...GUILD_ONLY,
    options: [
      {
        type: 1,
        name: "channel",
        description: "The team digest, in a private channel (Manage Server)",
        options: [
          // Required options come first in Discord's list, so the optional channel goes last.
          {
            type: 3,
            name: "timezone",
            description: "e.g. Europe/Berlin",
            required: true,
            autocomplete: true,
          },
          { type: 3, name: "times", description: "Local times, e.g. 09:00, 21:00 (default 09:00)" },
          {
            type: 7,
            name: "channel",
            description: "A private channel GitNotify is in (leave empty: GitNotify makes its own)",
            channel_types: [0],
          },
        ],
      },
      {
        type: 1,
        name: "me",
        description: "Your own digest, by DM or email: only what involves you",
        options: [
          {
            type: 3,
            name: "timezone",
            description: "e.g. Europe/Berlin",
            required: true,
            autocomplete: true,
          },
          { type: 3, name: "times", description: "Local times, e.g. 09:00, 21:00 (default 09:00)" },
          {
            type: 3,
            name: "via",
            description: "DM (default), or email through this server's relay",
            choices: [
              { name: "DM", value: "dm" },
              { name: "email", value: "email" },
            ],
          },
        ],
      },
      {
        type: 1,
        name: "off",
        description: "Stop a digest",
        options: [
          {
            type: 3,
            name: "which",
            description: "Which digest",
            required: true,
            choices: [
              { name: "my digest", value: "me" },
              { name: "the team digest (Manage Server)", value: "team" },
              { name: "email for this server (Manage Server)", value: "email" },
            ],
          },
        ],
      },
      {
        type: 1,
        name: "email",
        description: "Email digests through your own relay (Manage Server)",
        options: [{ type: 3, name: "url", description: "The relay's address, once it's deployed" }],
      },
      { type: 1, name: "preview", description: "Your digest right now, privately" },
    ],
  },
  {
    name: "forget-me",
    description: "Remove your GitNotify link and notification records in this server",
    type: 1,
    ...GUILD_ONLY,
  },
] as const;

/** The permission bits GitNotify cares about, for /gitnotify status. */
const PERMISSIONS: [string, bigint][] = [
  ["Administrator", ADMINISTRATOR],
  ["Manage Channels", 1n << 4n],
  ["Manage Roles", 1n << 28n],
  ["Manage Webhooks", 1n << 29n],
  ["View Channel", 1n << 10n],
  ["Send Messages", 1n << 11n],
  ["Embed Links", 1n << 14n],
  ["Read Message History", 1n << 16n],
];

export function permissionNames(bits: string | undefined): string[] {
  let value: bigint;
  try {
    value = BigInt(bits ?? "0");
  } catch {
    return [];
  }
  return PERMISSIONS.filter(([, bit]) => (value & bit) === bit).map(([name]) => name);
}

export function canManage(bits: string | undefined): boolean {
  try {
    const value = BigInt(bits ?? "0");
    return (value & MANAGE_GUILD) === MANAGE_GUILD || (value & ADMINISTRATOR) === ADMINISTRATOR;
  } catch {
    return false;
  }
}

export type CommandInteraction = {
  token?: string;
  guild_id?: string;
  app_permissions?: string;
  member?: { user?: { id?: string }; permissions?: string };
  data?: {
    name?: string;
    options?: {
      name?: string;
      type?: number;
      value?: string;
      options?: { name?: string; value?: string }[];
    }[];
  };
};

/** Per server and person: a few /setup, /github connect and /link a minute, so nobody can hammer Discord through us. */
async function tooFast(env: Env, what: string, guildId: string, userId: string): Promise<boolean> {
  if (!env.RL_COMMANDS) return false;
  const { success } = await env.RL_COMMANDS.limit({ key: `${what}:${guildId}:${userId}` });
  return !success;
}

/** The response body for a slash command (interaction response type 4). */
export async function handleCommand(
  env: Env,
  i: CommandInteraction,
): Promise<{ type: 4 | 5; data: Record<string, unknown> }> {
  const guildId = i.guild_id;
  const userId = i.member?.user?.id;
  const name = i.data?.name;
  const sub = i.data?.options?.[0]?.name;
  if (!guildId || !userId) return reply(notice("GitNotify commands work inside a server."));

  if (name === "gitnotify" && sub === "help") return reply(help());
  if (name === "gitnotify" && sub === "status") {
    // Discord's default_member_permissions can be overridden by admins; check again here.
    if (!canManage(i.member?.permissions))
      return reply(notice("`/gitnotify status` needs the **Manage Server** permission."));
    return reply(await status(env, guildId, userId, i.app_permissions));
  }
  if (
    (name === "setup" ||
      name === "link" ||
      (name === "github" && sub === "connect") ||
      (name === "gitnotify" && sub === "access")) &&
    (await tooFast(env, name, guildId, userId))
  )
    return reply(notice("That's a lot of requests in a short time. Give it a minute and try again."));
  if (name === "setup") {
    if (!canManage(i.member?.permissions))
      return reply(notice("`/setup` needs the **Manage Server** permission."));
    return startSetup(env, guildId, userId, i.app_permissions);
  }
  if (name === "gitnotify" && sub === "access") {
    if (!canManage(i.member?.permissions))
      return reply(notice("`/gitnotify access` needs the **Manage Server** permission."));
    return startAccess(env, guildId, userId, i.app_permissions);
  }
  if (name === "gitnotify" && sub === "repair") {
    if (!canManage(i.member?.permissions))
      return reply(notice("`/gitnotify repair` needs the **Manage Server** permission."));
    if (!i.token) return reply(notice("Discord didn't send a reply token; try again."));
    const job: RepairJob = {
      type: "repair",
      guildId,
      userId,
      token: i.token,
      deliveryId: `repair:${guildId}`,
      event: "repair",
      repo: "-",
    };
    await env.NOTIFY.send(job, { contentType: "json" });
    // Deferred: the repair job edits this private reply when it's done.
    return { type: 5, data: { flags: EPHEMERAL } };
  }
  if (name === "github" && sub === "connect") {
    if (!canManage(i.member?.permissions))
      return reply(notice("`/github connect` needs the **Manage Server** permission."));
    if (!env.GITHUB_APP_CLIENT_ID || !env.PUBLIC_URL)
      return reply(notice("GitHub sign-in isn't configured on this GitNotify yet."));
    const nonce = await createLinkSession(env.DB, guildId, userId);
    await audit(env.DB, `discord:${userId}`, "connect.start", guildId);
    return reply(
      message({
        accent: colours.waiting,
        heading: "Connect GitHub",
        lines: [
          "Sign in to GitHub and choose repositories. Only repositories **you administer** and GitNotify is installed on are offered.",
          "-# The link works once, for 10 minutes, only for you, only for this server. Nothing is shared in the channel.",
        ],
        buttons: [{ label: "Sign in with GitHub", url: `${env.PUBLIC_URL}/connect/${nonce}` }],
      }),
    );
  }
  if (name === "link") {
    if (!env.GITHUB_APP_CLIENT_ID || !env.PUBLIC_URL)
      return reply(notice("GitHub sign-in isn't configured on this GitNotify yet."));
    const nonce = await createLinkSession(env.DB, guildId, userId, Date.now(), "link");
    return reply(
      message({
        accent: colours.waiting,
        heading: "Link your GitHub account",
        lines: [
          "Sign in with GitHub so GitNotify knows which pull requests, reviews and incidents are yours in this server.",
          "-# The link works once, for 10 minutes, only for you. GitNotify reads your GitHub id and login, nothing else, and revokes the token straight away.",
        ],
        buttons: [{ label: "Sign in with GitHub", url: `${env.PUBLIC_URL}/connect/${nonce}` }],
      }),
    );
  }
  if (name === "notify") {
    const how = i.data?.options?.[0]?.value;
    if (how !== "dm" && how !== "mention" && how !== "off")
      return reply(notice("Pick how you'd like to be notified."));
    const ok = await setNotify(env.DB, guildId, userId, how as Notify);
    if (!ok) return reply(notice("You aren't linked in this server yet. Run `/link` first."));
    await audit(env.DB, `discord:${userId}`, "person.notify", `${guildId}:${how}`);
    return reply(
      notice(
        how === "dm"
          ? "Done: GitNotify will **DM you** about your reviews and incidents in this server."
          : how === "mention"
            ? "Done: GitNotify will **mention you** in the repository's channel about your reviews and incidents."
            : "Done: GitNotify **won't notify you** in this server. The cards still update in the channels.",
      ),
    );
  }
  if (name === "gitnotify" && sub === "people") {
    if (!canManage(i.member?.permissions))
      return reply(notice("`/gitnotify people` needs the **Manage Server** permission."));
    const people = await peopleIn(env.DB, guildId);
    const label: Record<string, string> = { dm: "DM", mention: "mention", off: "off" };
    return reply(
      message({
        accent: colours.neutral,
        heading: "People linked in this server",
        lines: people.length
          ? people.map((p) => `• <@${p.discordUserId}> → ${md(p.githubLogin)} · ${label[p.notify]}`)
          : ["Nobody yet. Anyone can run `/link`."],
        buttons: [],
      }),
    );
  }
  if (name === "digest")
    return reply(
      await digestCommand(env, {
        guildId,
        userId,
        manage: canManage(i.member?.permissions),
        ...(sub ? { sub } : {}),
        ...(i.data?.options?.[0]?.options ? { options: i.data.options[0].options } : {}),
      }),
    );
  if (name === "forget-me")
    return reply(
      message({
        accent: colours.waiting,
        heading: "Forget you in this server?",
        lines: [
          "This removes your GitNotify link here and your notification records. GitNotify won't notify you here until you `/link` again.",
        ],
        buttons: [],
        actions: [
          { label: "Yes, forget me", customId: `forget:yes:${userId}`, primary: true },
          { label: "Cancel", customId: `forget:no:${userId}` },
        ],
      }),
    );
  return reply(notice("That command isn't recognised."));
}

function reply(body: DiscordMessage) {
  return { type: 4 as const, data: { ...body, flags: body.flags | EPHEMERAL } };
}

function notice(text: string): DiscordMessage {
  return message({ accent: colours.neutral, heading: "GitNotify", lines: [text], buttons: [] });
}

function help(): DiscordMessage {
  return message({
    accent: colours.neutral,
    heading: "GitNotify",
    lines: [
      "Live cards for pull requests, CI and deploys, edited in place instead of a stream of messages. CI or deploy breakages get an **owner** (whoever merged the change), with buttons to take or hand them over.",
      "",
      "**Commands**",
      "`/github connect`: sign in to GitHub and connect repositories you administer (Manage Server)",
      "`/setup`: create private channels for connected repositories (Manage Server)",
      "`/gitnotify access`: change which roles can see GitNotify's channels (Manage Server)",
      "`/gitnotify repair`: recreate anything GitNotify set up that was deleted or moved (Manage Server)",
      "`/gitnotify status`: what this server follows and who is linked (Manage Server)",
      "`/link`: link your GitHub account here · `/notify`: mention, DM, or off",
      "`/digest channel`: a team digest in a private channel (Manage Server) · `/digest me`: yours, by DM · `/digest preview`",
      "`/gitnotify people`: who is linked here (Manage Server)",
      "`/forget-me`: remove your link and notification records here",
      "",
    ],
    buttons: [],
  });
}

async function status(
  env: Env,
  guildId: string,
  userId: string,
  appPermissions: string | undefined,
): Promise<DiscordMessage> {
  const { results: routes } = await env.DB.prepare(
    `SELECT s.full_name, r.kind, r.channel_id, r.paused, r.needs_repair FROM discord_routes r
     LEFT JOIN repo_settings s ON s.repo_id = r.repo_id WHERE r.guild_id = ? ORDER BY s.full_name, r.kind`,
  )
    .bind(guildId)
    .all<{
      full_name: string | null;
      kind: string;
      channel_id: string;
      paused: number;
      needs_repair: number;
    }>();
  const people = await peopleIn(env.DB, guildId);
  const me = people.find((p) => p.discordUserId === userId);
  const pending = (await connectedRepos(env.DB, guildId)).filter((r) => !r.routed);
  const byRepo = new Map<string, string[]>();
  for (const r of routes) {
    const list = byRepo.get(r.full_name ?? "?") ?? [];
    list.push(
      `${r.kind} <#${r.channel_id}>${r.needs_repair ? " ⚠️ needs `/gitnotify repair`" : r.paused ? " ⏸️ paused (GitHub access suspended)" : ""}`,
    );
    byRepo.set(r.full_name ?? "?", list);
  }
  const perms = permissionNames(appPermissions);
  const team = await env.DB.prepare(
    "SELECT channel_id, tz, times FROM discord_digests WHERE guild_id = ? AND kind = 'team' AND via != 'off'",
  )
    .bind(guildId)
    .first<{ channel_id: string; tz: string; times: string }>();
  const personal = await env.DB.prepare(
    "SELECT count(*) n FROM discord_digests WHERE guild_id = ? AND kind = 'person' AND via != 'off'",
  )
    .bind(guildId)
    .first<{ n: number }>();
  const relay = await env.DB.prepare("SELECT status FROM discord_email_relays WHERE guild_id = ?")
    .bind(guildId)
    .first<{ status: string }>();
  const relayText: Record<string, string> = {
    active: "on",
    pending: "set up, not tested yet (`/digest email url:`)",
    paused: "⏸️ paused after failures (test it again with `/digest email url:`)",
  };
  return message({
    accent: colours.neutral,
    heading: "GitNotify status",
    lines: [
      byRepo.size
        ? `**Follows ${byRepo.size} ${byRepo.size === 1 ? "repository" : "repositories"}**`
        : pending.length
          ? "**Follows nothing yet.** Run `/setup` to create channels for the connected repositories below."
          : "**Follows nothing yet.** Run `/github connect`, then `/setup`.",
      ...[...byRepo.entries()].map(([repo, where]) => `• ${md(repo)}: ${where.join(" · ")}`),
      ...(pending.length
        ? ["", "**Connected, not set up yet** (run `/setup`)", ...pending.map((r) => `• ${md(r.fullName)}`)]
        : []),
      "",
      `**People linked:** ${people.length}${me ? ` (including you, as ${md(me.githubLogin)}, notified by ${me.notify === "dm" ? "DM" : me.notify})` : " (you aren't linked: `/link`)"}`,
      `**Digests:** ${team ? `team digest in <#${team.channel_id}> at ${(JSON.parse(team.times) as string[]).join(", ")} (${team.tz})` : "no team digest (`/digest channel`)"} · ${personal?.n ?? 0} personal · email ${builtInEmail(env, guildId) ? "built in" : relay ? relayText[relay.status] : "off (`/digest email`)"}`,
      `**Bot permissions here:** ${perms.length ? perms.join(", ") : "none (it only posts through webhooks and DMs)"}`,
    ],
    buttons: [],
  });
}

export async function forgetMe(env: Env, guildId: string, userId: string): Promise<DiscordMessage> {
  const linked = await env.DB.prepare("DELETE FROM discord_people WHERE guild_id = ? AND discord_user_id = ?")
    .bind(guildId, userId)
    .run();
  const ledger = await env.DB.prepare("DELETE FROM sends WHERE target = ?").bind(`dm:${userId}`).run();
  await env.DB.prepare(
    "DELETE FROM discord_digests WHERE guild_id = ? AND kind = 'person' AND discord_user_id = ?",
  )
    .bind(guildId, userId)
    .run();
  await audit(env.DB, `discord:${userId}`, "person.forget", guildId);
  const removed = linked.meta.changes + ledger.meta.changes;
  return notice(
    removed
      ? `Done: your GitNotify link in this server${linked.meta.changes ? "" : " (none existed)"} and ${ledger.meta.changes} notification record(s) are gone. GitNotify won't notify you here unless you link again.`
      : "Nothing to forget: GitNotify holds no link or notification records for you in this server.",
  );
}

/** Overwrites the global command set (idempotent). Uses the bot token held by the Worker. */
export async function registerCommands(env: Env): Promise<{ status: number; names?: string[] }> {
  const res = await fetch(`https://discord.com/api/v10/applications/${env.DISCORD_APPLICATION_ID}/commands`, {
    method: "PUT",
    headers: { authorization: `Bot ${env.DISCORD_BOT_TOKEN}`, "content-type": "application/json" },
    body: JSON.stringify(COMMANDS),
  });
  if (!res.ok) return { status: res.status };
  const list = (await res.json()) as { name: string }[];
  return { status: res.status, names: list.map((c) => c.name) };
}
