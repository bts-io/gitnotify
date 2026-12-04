import { trackRepo } from "../core/store";
import { audit } from "../shared/audit";
import { colours, md } from "./message";
import {
  bot,
  botAvatar,
  EMBED_LINKS,
  editOriginal,
  loading,
  MANAGE_WEBHOOKS,
  missing,
  READ_MESSAGE_HISTORY,
  SEND_MESSAGES,
  SETUP_PERMISSIONS,
  VIEW_CHANNEL,
} from "./rest";
import { describeWebhook } from "./send";
import { connectedRepos, type RouteKind, saveRoute, saveWebhook, webhookUrl } from "./store";

/**
 * /setup, /gitnotify access and /gitnotify repair. The wizard is a private message whose state lives in `setup_sessions`;
 * creating runs as a queue job (Discord allows 3 s for a reply) that builds a private category, channels, overwrites
 * and app-owned webhooks with the bot's own REST calls, then edits the wizard with the result. Access reuses the same
 * wizard to change which roles can read what was built. Repair restores exactly what was recorded in
 * `discord_layouts` (place, privacy, webhooks), never broader.
 */

const EPHEMERAL = 1 << 6;
/** 3 channels each (a category per repository) stays well inside Discord's 500 channels per server. */
export const MAX_REPOS = 50;
const V2 = 1 << 15;
export const INVITE = (appId: string) =>
  `https://discord.com/oauth2/authorize?client_id=${appId}&scope=bot%20applications.commands&permissions=${SETUP_PERMISSIONS}&integration_type=0`;

type Session = {
  id: string;
  guildId: string;
  userId: string;
  repos: number[];
  roles: string[];
  layout: "repo" | "shared";
  status: string;
  mode: "setup" | "access";
};
export type SetupJob = {
  type: "setup";
  sessionId: string;
  token: string;
  deliveryId: string;
  event: string;
  repo: string;
};
export type RepairJob = {
  type: "repair";
  guildId: string;
  userId: string;
  /** The deferred reply to edit; absent when GitNotify repairs a server by itself (re-added, or the admin API). */
  token?: string;
  deliveryId: string;
  event: string;
  repo: string;
};

// ── The wizard ─────────────────────────────────────────────────────────────────────────────────────────────

/** /setup: a new wizard, or why it can't start. */
export async function startSetup(
  env: Env,
  guildId: string,
  userId: string,
  appPermissions: string | undefined,
) {
  const lacking = missing(appPermissions, SETUP_PERMISSIONS);
  if (lacking.length)
    return reply(
      text(
        "GitNotify needs more permissions here",
        [
          `To build channels it needs: **${lacking.join(", ")}**. It never needs Administrator, and it never reads messages.`,
          "Re-invite it with the setup permissions (you stay in control; you can review them on the next screen):",
        ],
        colours.waiting,
        [{ label: "Re-invite with setup permissions", url: INVITE(env.DISCORD_APPLICATION_ID) }],
      ),
    );
  const pending = (await connectedRepos(env.DB, guildId)).filter((r) => !r.routed);
  if (!pending.length) {
    const any = (await connectedRepos(env.DB, guildId)).length;
    return reply(
      text("Nothing to set up", [
        any
          ? "Every connected repository already has its channels."
          : "Connect repositories first with `/github connect`.",
        ...(any
          ? [
              "",
              "To change who can see them: `/gitnotify access`.",
              "If channels or categories were deleted or moved: `/gitnotify repair`.",
              "To add repositories: `/github connect`.",
            ]
          : []),
      ]),
    );
  }
  const id = sessionId();
  const now = Date.now();
  await env.DB.prepare(
    "INSERT INTO setup_sessions (id, guild_id, discord_user_id, repos, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?)",
  )
    .bind(
      id,
      guildId,
      userId,
      JSON.stringify(pending.slice(0, 25).map((r) => r.repoId)),
      now,
      now + 15 * 60 * 1000,
    )
    .run();
  const session = (await loadSession(env.DB, id))!;
  return { type: 4 as const, data: { ...(await wizard(env, session)), flags: EPHEMERAL | V2 } };
}

/** /gitnotify access: the same wizard, to change which roles can read the channels /setup built. */
export async function startAccess(
  env: Env,
  guildId: string,
  userId: string,
  appPermissions: string | undefined,
) {
  const lacking = missing(appPermissions, SETUP_PERMISSIONS);
  if (lacking.length)
    return reply(
      text(
        "GitNotify needs more permissions here",
        [`To change channel access it needs: **${lacking.join(", ")}**.`],
        colours.waiting,
        [{ label: "Re-invite with setup permissions", url: INVITE(env.DISCORD_APPLICATION_ID) }],
      ),
    );
  const layouts = await layoutsIn(env.DB, guildId);
  if (!layouts.length) return reply(text("Nothing to change", ["Nothing here was set up by `/setup` yet."]));
  const roles = [...new Set(layouts.map((l) => l.roles))];
  const id = sessionId();
  const now = Date.now();
  await env.DB.prepare(
    "INSERT INTO setup_sessions (id, guild_id, discord_user_id, repos, roles, mode, created_at, expires_at) VALUES (?, ?, ?, ?, ?, 'access', ?, ?)",
  )
    .bind(
      id,
      guildId,
      userId,
      JSON.stringify(layouts.slice(0, 25).map((l) => l.repo_id)),
      // Start from today's roles when every repository shares them; otherwise the admin picks afresh.
      roles.length === 1 ? roles[0]! : "[]",
      now,
      now + 15 * 60 * 1000,
    )
    .run();
  const session = (await loadSession(env.DB, id))!;
  return { type: 4 as const, data: { ...(await wizard(env, session)), flags: EPHEMERAL | V2 } };
}

const sessionId = () =>
  btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(12))))
    .replace(/\+/g, "-")
    .replace(/\//g, "_");

/** A click or selection in the wizard (custom id `setup:<session>:<action>[:<arg>]`). */
export async function onSetupComponent(
  env: Env,
  i: {
    token?: string;
    guild_id?: string;
    member?: { user?: { id?: string } };
    data?: { custom_id?: string; values?: string[] };
  },
) {
  const m = /^setup:([A-Za-z0-9_-]{16}):(repos|roles|layout|create|cancel)(?::(repo|shared))?$/.exec(
    i.data?.custom_id ?? "",
  );
  if (!m) return update(text("This button isn't recognised.", []));
  const session = await loadSession(env.DB, m[1]!);
  if (session?.status !== "open")
    return update(text("This setup has finished or expired", ["Run `/setup` again."]));
  if (session.userId !== i.member?.user?.id || session.guildId !== i.guild_id)
    return {
      type: 4,
      data: {
        content: "Only the person who ran `/setup` can use this.",
        flags: EPHEMERAL,
        allowed_mentions: { parse: [] },
      },
    };
  const action = m[2];
  if (action === "repos") {
    const allowed = new Set(
      session.mode === "access"
        ? (await layoutsIn(env.DB, session.guildId)).map((l) => l.repo_id)
        : (await connectedRepos(env.DB, session.guildId)).filter((r) => !r.routed).map((r) => r.repoId),
    );
    session.repos = (i.data?.values ?? []).map(Number).filter((n) => allowed.has(n));
  } else if (action === "roles") {
    // @everyone's role id is the server's id: picking it would make the channels public, so it's never accepted.
    session.roles = (i.data?.values ?? [])
      .filter((v) => /^\d{5,20}$/.test(v) && v !== session.guildId)
      .slice(0, 10);
  } else if (action === "layout") {
    session.layout = m[3] === "shared" ? "shared" : "repo";
  } else if (action === "cancel") {
    await env.DB.prepare("UPDATE setup_sessions SET status = 'cancelled' WHERE id = ?")
      .bind(session.id)
      .run();
    return update(
      text(session.mode === "access" ? "Nothing changed" : "Setup cancelled", [
        session.mode === "access" ? "Access is as it was." : "Nothing was created.",
      ]),
    );
  } else if (action === "create") {
    if (!session.repos.length) return update(await wizard(env, session, "Pick at least one repository."));
    if (session.mode === "access") {
      if (!i.token) return update(text("Discord didn't send a reply token; run the command again.", []));
      await env.DB.prepare("UPDATE setup_sessions SET status = 'running' WHERE id = ?")
        .bind(session.id)
        .run();
      await env.NOTIFY.send(
        {
          type: "setup",
          sessionId: session.id,
          token: i.token,
          deliveryId: `access:${session.id}`,
          event: "access",
          repo: "-",
        } satisfies SetupJob,
        { contentType: "json" },
      );
      await audit(
        env.DB,
        `discord:${session.userId}`,
        "access.start",
        `${session.guildId}:${session.repos.join(",")}`,
      );
      return update(
        text(
          `${await loading(env)} Updating access…`,
          ["This message will update when it's done."],
          colours.waiting,
        ),
      );
    }
    const routed = await env.DB.prepare(
      "SELECT count(DISTINCT repo_id) n FROM discord_routes WHERE guild_id = ?",
    )
      .bind(session.guildId)
      .first<{ n: number }>();
    if ((routed?.n ?? 0) + session.repos.length > MAX_REPOS)
      return update(
        await wizard(
          env,
          session,
          `A server can follow up to ${MAX_REPOS} repositories (Discord's 500-channel limit). Pick fewer.`,
        ),
      );
    if (!i.token) return update(text("Discord didn't send a reply token; run `/setup` again.", []));
    await env.DB.prepare("UPDATE setup_sessions SET status = 'running' WHERE id = ?").bind(session.id).run();
    const job: SetupJob = {
      type: "setup",
      sessionId: session.id,
      token: i.token,
      deliveryId: `setup:${session.id}`,
      event: "setup",
      repo: "-",
    };
    await env.NOTIFY.send(job, { contentType: "json" });
    await audit(
      env.DB,
      `discord:${session.userId}`,
      "setup.start",
      `${session.guildId}:${session.repos.join(",")}`,
    );
    return update(
      text(
        `${await loading(env)} Creating channels…`,
        ["This takes a few seconds; this message will update when it's done."],
        colours.waiting,
      ),
    );
  }
  await env.DB.prepare("UPDATE setup_sessions SET repos = ?, roles = ?, layout = ? WHERE id = ?")
    .bind(JSON.stringify(session.repos), JSON.stringify(session.roles), session.layout, session.id)
    .run();
  return update(await wizard(env, session));
}

async function wizard(env: Env, s: Session, problem?: string) {
  if (s.mode === "access") return accessWizard(env, s, problem);
  const repos = (await connectedRepos(env.DB, s.guildId)).filter((r) => !r.routed).slice(0, 25);
  const chosen = new Set(s.repos);
  const names = repos.filter((r) => chosen.has(r.repoId)).map((r) => md(r.fullName));
  const components: unknown[] = [
    {
      type: 10,
      content: [
        "### Set up GitNotify",
        "Pick repositories, a layout, and who can see the channels. They are **private by default**: only server admins (and anyone in the roles you pick, read-only) can see them.",
        ...(problem ? [`**${problem}**`] : []),
      ].join("\n"),
    },
    { type: 14, divider: true, spacing: 1 },
    {
      type: 1,
      components: [
        {
          type: 3,
          custom_id: `setup:${s.id}:repos`,
          placeholder: "Repositories",
          min_values: 1,
          max_values: Math.max(1, repos.length),
          options: repos.map((r) => ({
            label: r.fullName.slice(0, 100),
            value: String(r.repoId),
            default: chosen.has(r.repoId),
          })),
        },
      ],
    },
    {
      type: 1,
      components: [
        {
          type: 2,
          style: s.layout === "repo" ? 1 : 2,
          label: "📁 A category per repository",
          custom_id: `setup:${s.id}:layout:repo`,
        },
        {
          type: 2,
          style: s.layout === "shared" ? 1 : 2,
          label: "🗂️ One shared category",
          custom_id: `setup:${s.id}:layout:shared`,
        },
      ],
    },
    {
      type: 1,
      components: [
        {
          type: 6,
          custom_id: `setup:${s.id}:roles`,
          placeholder: "Who else can see them (optional, read-only)",
          min_values: 0,
          max_values: 10,
          default_values: s.roles.map((id) => ({ id, type: "role" })),
        },
      ],
    },
    {
      type: 10,
      content: `-# ${names.length ? `Will create for ${names.join(", ")}` : "No repositories picked"} · ${
        s.layout === "repo" ? "📁 one category each, with #activity and #deploys" : "🗂️ one GitNotify category"
      } · ${s.roles.length ? `${s.roles.length} role(s) can read` : "private"}`,
    },
    {
      type: 1,
      components: [
        { type: 2, style: 3, label: "Create", custom_id: `setup:${s.id}:create`, disabled: !names.length },
        { type: 2, style: 2, label: "Cancel", custom_id: `setup:${s.id}:cancel` },
      ],
    },
  ];
  return {
    components: [{ type: 17, accent_color: colours.neutral, components }],
    allowed_mentions: { parse: [] },
  };
}

const readers = (roles: string[]) =>
  roles.length ? `${roles.map((r) => `<@&${r}>`).join(", ")} can read` : "private (admins only)";

async function accessWizard(env: Env, s: Session, problem?: string) {
  const layouts = (await layoutsIn(env.DB, s.guildId)).slice(0, 25);
  const chosen = new Set(s.repos);
  const name = (l: { full_name: string | null; repo_id: number }) => md(l.full_name ?? String(l.repo_id));
  const components: unknown[] = [
    {
      type: 10,
      content: [
        "### Who can see GitNotify's channels",
        "Pick repositories and the roles that may read their channels. Roles you leave out lose access; server admins always see them.",
        "",
        "**Today**",
        ...layouts.map((l) => `• ${name(l)}: ${readers(JSON.parse(l.roles) as string[])}`),
        ...(problem ? ["", `**${problem}**`] : []),
      ].join("\n"),
    },
    { type: 14, divider: true, spacing: 1 },
    {
      type: 1,
      components: [
        {
          type: 3,
          custom_id: `setup:${s.id}:repos`,
          placeholder: "Repositories",
          min_values: 1,
          max_values: Math.max(1, layouts.length),
          options: layouts.map((l) => ({
            label: (l.full_name ?? String(l.repo_id)).slice(0, 100),
            value: String(l.repo_id),
            default: chosen.has(l.repo_id),
          })),
        },
      ],
    },
    {
      type: 1,
      components: [
        {
          type: 6,
          custom_id: `setup:${s.id}:roles`,
          placeholder: "Roles that can read (none = admins only)",
          min_values: 0,
          max_values: 10,
          default_values: s.roles.map((id) => ({ id, type: "role" })),
        },
      ],
    },
    {
      type: 10,
      content: `-# ${chosen.size ? `${chosen.size} ${chosen.size === 1 ? "repository" : "repositories"}` : "No repositories picked"} → ${readers(s.roles)}`,
    },
    {
      type: 1,
      components: [
        { type: 2, style: 3, label: "Apply", custom_id: `setup:${s.id}:create`, disabled: !chosen.size },
        { type: 2, style: 2, label: "Cancel", custom_id: `setup:${s.id}:cancel` },
      ],
    },
  ];
  return {
    components: [{ type: 17, accent_color: colours.neutral, components }],
    allowed_mentions: { parse: [] },
  };
}

// ── Building ───────────────────────────────────────────────────────────────────────────────────────────────

/** Private by default: nobody but admins and the bot; chosen roles may read. Channels are logs, so nobody posts. */
export function overwrites(guildId: string, botId: string, roles: string[]) {
  return [
    { id: guildId, type: 0, allow: "0", deny: String(VIEW_CHANNEL | SEND_MESSAGES) },
    // The bot keeps its own access, so it can never lock itself out of what it built.
    {
      id: botId,
      type: 1,
      allow: String(VIEW_CHANNEL | SEND_MESSAGES | EMBED_LINKS | READ_MESSAGE_HISTORY | MANAGE_WEBHOOKS),
      deny: "0",
    },
    ...roles.map((id) => ({ id, type: 0, allow: String(VIEW_CHANNEL | READ_MESSAGE_HISTORY), deny: "0" })),
  ];
}

const slug = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 80) || "repo";

type LayoutRow = Layout & { repo_id: number; full_name: string | null };

async function layoutsIn(db: D1Database, guildId: string): Promise<LayoutRow[]> {
  const { results } = await db
    .prepare(
      `SELECT l.repo_id, l.layout, l.category_id, l.activity_channel_id, l.deploys_channel_id, l.roles, s.full_name
       FROM discord_layouts l LEFT JOIN repo_settings s ON s.repo_id = l.repo_id WHERE l.guild_id = ? ORDER BY s.full_name`,
    )
    .bind(guildId)
    .all<LayoutRow>();
  return results;
}

/** Can @everyone see it? Everything GitNotify builds denies @everyone View Channel. */
export function isPrivate(channel: Record<string, unknown> | undefined, guildId: string): boolean {
  const list = (channel?.permission_overwrites ?? []) as { id?: string; deny?: string }[];
  const everyone = list.find((o) => o.id === guildId);
  try {
    return (BigInt(everyone?.deny ?? "0") & VIEW_CHANNEL) === VIEW_CHANNEL;
  } catch {
    return false;
  }
}

type Layout = {
  layout: string;
  category_id: string;
  activity_channel_id: string | null;
  deploys_channel_id: string | null;
  roles: string;
};

/** The setup job: builds what the session asked for, resumable after a retry (each created id is saved at once). */
export async function runSetup(env: Env, job: SetupJob): Promise<void> {
  const s = await loadSession(env.DB, job.sessionId);
  if (s?.status !== "running") return;
  if (s.mode === "access") return runAccess(env, job, s);
  const repos = (await connectedRepos(env.DB, s.guildId)).filter((r) => s.repos.includes(r.repoId));
  const lines: string[] = [];
  let failed = false;
  for (const repo of repos) {
    try {
      const made = await build(env, s.guildId, repo, s.layout, s.roles);
      lines.push(`✅ ${md(repo.fullName)}: <#${made.activity}> · <#${made.deploys}>`);
    } catch (e) {
      if (e instanceof Error && e.name === "RetryLater") throw e;
      failed = true;
      lines.push(`❌ ${md(repo.fullName)}: ${md(String((e as Error).message), 200)}`);
    }
  }
  await env.DB.prepare("UPDATE setup_sessions SET status = ? WHERE id = ?")
    .bind(failed ? "failed" : "done", s.id)
    .run();
  await audit(
    env.DB,
    `discord:${s.userId}`,
    failed ? "setup.partial" : "setup.done",
    `${s.guildId}:${s.repos.join(",")}`,
  );
  await editOriginal(env, job.token, {
    ...text(
      failed ? "Setup finished with problems" : "GitNotify is set up",
      [
        ...lines,
        "",
        failed
          ? "Run `/setup` again after fixing the problem; what was created is kept."
          : "New pull requests and runs will appear there. `/gitnotify status` shows everything; `/gitnotify repair` fixes anything deleted later.",
      ],
      failed ? colours.failure : colours.success,
    ),
  });
}

async function build(
  env: Env,
  guildId: string,
  repo: { repoId: number; fullName: string },
  layout: "repo" | "shared",
  roles: string[],
) {
  const botId = env.DISCORD_APPLICATION_ID;
  const perms = overwrites(guildId, botId, roles);
  let row = await env.DB.prepare("SELECT * FROM discord_layouts WHERE guild_id = ? AND repo_id = ?")
    .bind(guildId, repo.repoId)
    .first<Layout>();
  if (!row) {
    let categoryId: string | undefined;
    if (layout === "shared") {
      const shared = await env.DB.prepare(
        "SELECT category_id FROM discord_layouts WHERE guild_id = ? AND layout = 'shared' LIMIT 1",
      )
        .bind(guildId)
        .first<{ category_id: string }>();
      if (shared && (await bot(env, "GET", `/channels/${shared.category_id}`)).ok)
        categoryId = shared.category_id;
    }
    if (!categoryId)
      categoryId = await createChannel(env, guildId, {
        name:
          layout === "shared" ? "GitNotify" : (repo.fullName.split("/")[1] ?? repo.fullName).slice(0, 100),
        type: 4,
        permission_overwrites: perms,
      });
    await env.DB.prepare(
      "INSERT INTO discord_layouts (guild_id, repo_id, layout, category_id, roles, created_at) VALUES (?, ?, ?, ?, ?, ?)",
    )
      .bind(guildId, repo.repoId, layout, categoryId, JSON.stringify(roles), Date.now())
      .run();
    row = {
      layout,
      category_id: categoryId,
      activity_channel_id: null,
      deploys_channel_id: null,
      roles: JSON.stringify(roles),
    };
  }
  const out: Record<RouteKind, string> = { activity: "", deploys: "" };
  for (const kind of ["activity", "deploys"] as RouteKind[]) {
    const column = kind === "activity" ? "activity_channel_id" : "deploys_channel_id";
    let channelId = row[column];
    if (!channelId) {
      const name =
        row.layout === "shared" ? `${slug(repo.fullName.split("/")[1] ?? repo.fullName)}-${kind}` : kind;
      channelId = await createChannel(env, guildId, {
        name,
        type: 0,
        parent_id: row.category_id,
        topic: `GitNotify: ${kind === "activity" ? "live pull request cards" : "live CI and deploy cards"} for ${repo.fullName}`,
        permission_overwrites: overwrites(guildId, botId, JSON.parse(row.roles) as string[]),
      });
      await env.DB.prepare(`UPDATE discord_layouts SET ${column} = ? WHERE guild_id = ? AND repo_id = ?`)
        .bind(channelId, guildId, repo.repoId)
        .run();
    }
    await ensureWebhook(env, guildId, channelId);
    await saveRoute(env.DB, { guildId, repoId: repo.repoId, kind, channelId });
    out[kind] = channelId;
  }
  await trackRepo(env.DB, { repoId: repo.repoId, fullName: repo.fullName });
  await env.DB.prepare(
    "UPDATE discord_routes SET paused = 0, needs_repair = 0 WHERE guild_id = ? AND repo_id = ?",
  )
    .bind(guildId, repo.repoId)
    .run();
  return out;
}

/** The access job: each chosen repository's channels (and its own category) get exactly the picked roles. */
async function runAccess(env: Env, job: SetupJob, s: Session): Promise<void> {
  const layouts = await layoutsIn(env.DB, s.guildId);
  const sharedBefore = sharedRoles(layouts);
  const lines: string[] = [];
  let failed = false;
  for (const l of layouts.filter((l) => s.repos.includes(l.repo_id))) {
    const name = md(l.full_name ?? String(l.repo_id));
    try {
      const targets = [l.activity_channel_id, l.deploys_channel_id].filter((c): c is string => !!c);
      if (l.layout !== "shared") targets.push(l.category_id);
      await setRoles(env, targets, JSON.parse(l.roles) as string[], s.roles);
      await env.DB.prepare("UPDATE discord_layouts SET roles = ? WHERE guild_id = ? AND repo_id = ?")
        .bind(JSON.stringify(s.roles), s.guildId, l.repo_id)
        .run();
      l.roles = JSON.stringify(s.roles);
      lines.push(`✅ ${name}: ${readers(s.roles)}`);
    } catch (e) {
      if (e instanceof Error && e.name === "RetryLater") throw e;
      failed = true;
      lines.push(`❌ ${name}: ${md(String((e as Error).message), 200)}`);
    }
  }
  // A shared category is shown to the roles of every repository in it.
  const shared = layouts.filter((l) => l.layout === "shared");
  if (shared.length) {
    try {
      await setRoles(env, [...new Set(shared.map((l) => l.category_id))], sharedBefore, sharedRoles(layouts));
    } catch (e) {
      if (e instanceof Error && e.name === "RetryLater") throw e;
      failed = true;
      lines.push(`❌ the GitNotify category: ${md(String((e as Error).message), 200)}`);
    }
  }
  await env.DB.prepare("UPDATE setup_sessions SET status = ? WHERE id = ?")
    .bind(failed ? "failed" : "done", s.id)
    .run();
  await audit(
    env.DB,
    `discord:${s.userId}`,
    failed ? "access.partial" : "access.done",
    `${s.guildId}:${s.roles.join(",")}`,
  );
  await editOriginal(env, job.token, {
    ...text(
      failed ? "Access updated with problems" : "Access updated",
      [...lines, ...(failed ? ["", "A missing channel? Run `/gitnotify repair`, then try again."] : [])],
      failed ? colours.failure : colours.success,
    ),
  });
}

const sharedRoles = (layouts: LayoutRow[]) => [
  ...new Set(layouts.filter((l) => l.layout === "shared").flatMap((l) => JSON.parse(l.roles) as string[])),
];

/** Roles that lose access have their overwrite removed; the rest are (re)written read-only. */
async function setRoles(env: Env, channels: string[], before: string[], after: string[]): Promise<void> {
  for (const channel of channels) {
    for (const role of before.filter((r) => !after.includes(r))) {
      const r = await bot(env, "DELETE", `/channels/${channel}/permissions/${role}`);
      if (!r.ok && r.status !== 404) throw new Error(explain(r.status, r.data, "removing a role"));
    }
    for (const role of after) {
      const r = await bot(env, "PUT", `/channels/${channel}/permissions/${role}`, {
        type: 0,
        allow: String(VIEW_CHANNEL | READ_MESSAGE_HISTORY),
        deny: "0",
      });
      if (!r.ok)
        throw new Error(
          r.status === 404 ? "a channel is missing" : explain(r.status, r.data, "giving a role access"),
        );
    }
  }
}

async function createChannel(env: Env, guildId: string, body: Record<string, unknown>): Promise<string> {
  const r = await bot(env, "POST", `/guilds/${guildId}/channels`, body);
  if (!r.ok || typeof r.data?.id !== "string")
    throw new Error(explain(r.status, r.data, `creating ${String(body.name)}`));
  return r.data.id;
}

/** A working app-owned webhook for the channel: kept if Discord still knows it, created otherwise. */
export async function ensureWebhook(env: Env, guildId: string, channelId: string): Promise<void> {
  const existing = await webhookUrl(env.DB, env.GITNOTIFY_MASTER_KEY, guildId, channelId);
  const alive = existing ? await describeWebhook(existing) : undefined;
  if (alive) {
    await ensureAvatar(env, alive);
    return;
  }
  const picture = await botAvatar(env);
  const r = await bot(env, "POST", `/channels/${channelId}/webhooks`, {
    name: "GitNotify",
    ...(picture ? { avatar: picture } : {}),
  });
  if (!r.ok || typeof r.data?.id !== "string" || typeof r.data?.token !== "string")
    throw new Error(explain(r.status, r.data, "creating the webhook"));
  await saveWebhook(env.DB, env.GITNOTIFY_MASTER_KEY, {
    guildId,
    channelId,
    webhookId: r.data.id,
    url: `https://discord.com/api/webhooks/${r.data.id}/${r.data.token}`,
  });
}

/** Puts back the recorded access (narrowing only: repair never adds a role that wasn't recorded). */
async function putOverwrites(env: Env, channelId: string, list: unknown[]): Promise<void> {
  const r = await bot(env, "PATCH", `/channels/${channelId}`, { permission_overwrites: list });
  if (!r.ok) throw new Error(explain(r.status, r.data, "restoring privacy"));
}

/** Webhooks made before they carried the bot's picture get it now. Best effort: a card without it still works. */
async function ensureAvatar(env: Env, hook: { id: string; avatar?: string }): Promise<boolean> {
  if (hook.avatar) return false;
  const picture = await botAvatar(env);
  if (!picture) return false;
  return (await bot(env, "PATCH", `/webhooks/${hook.id}`, { avatar: picture })).ok;
}

function explain(status: number, data: Record<string, unknown> | undefined, what: string): string {
  const code = typeof data?.code === "number" ? data.code : undefined;
  if (status === 403)
    return `Discord refused ${what} (missing permission${code === 60003 ? ": the server requires 2FA for the app owner" : ""}).`;
  if (code === 30013) return "This server has reached Discord's 500-channel limit.";
  if (code === 30007) return "This channel has reached Discord's 15-webhook limit.";
  return `Discord answered ${status} while ${what}.`;
}

// ── Repair ─────────────────────────────────────────────────────────────────────────────────────────────────

/** Recreates only what's missing, with the recorded access; hand-made routes are reported, not touched. */
export async function runRepair(env: Env, job: RepairJob): Promise<void> {
  const layouts = await layoutsIn(env.DB, job.guildId);
  const lines: string[] = [];
  const app = env.DISCORD_APPLICATION_ID;
  for (const l of layouts) {
    const fixed: string[] = [];
    // Still there, but GitNotify can't see it: removing the bot from a server drops its access to private channels.
    const hidden: string[] = [];
    const lostAccess = (what: string) => {
      // Repairing by itself (a re-added server), it doesn't build duplicates next to channels people can still see.
      if (!job.token) throw new LostAccess();
      hidden.push(what);
    };
    const roles = JSON.parse(l.roles) as string[];
    const categoryRoles = l.layout === "shared" ? sharedRoles(layouts) : roles;
    try {
      const category = await bot(env, "GET", `/channels/${l.category_id}`);
      if (category.ok && !isPrivate(category.data, job.guildId)) {
        await putOverwrites(env, l.category_id, overwrites(job.guildId, app, categoryRoles));
        fixed.push("the category's privacy");
      }
      if (!category.ok) {
        if (category.status === 403) lostAccess("category");
        const id = await createChannel(env, job.guildId, {
          name:
            l.layout === "shared" ? "GitNotify" : (l.full_name?.split("/")[1] ?? "gitnotify").slice(0, 100),
          type: 4,
          permission_overwrites: overwrites(job.guildId, app, categoryRoles),
        });
        await env.DB.prepare(
          "UPDATE discord_layouts SET category_id = ? WHERE guild_id = ? AND category_id = ?",
        )
          .bind(id, job.guildId, l.category_id)
          .run();
        l.category_id = id;
        fixed.push("category");
      }
      for (const kind of ["activity", "deploys"] as RouteKind[]) {
        const column = kind === "activity" ? "activity_channel_id" : "deploys_channel_id";
        const channelId = l[column];
        const channel = channelId ? await bot(env, "GET", `/channels/${channelId}`) : undefined;
        if (channelId && channel?.ok) {
          // Deleting a category in Discord leaves its channels behind, uncategorised: put them back.
          if (channel.data?.parent_id !== l.category_id) {
            const r = await bot(env, "PATCH", `/channels/${channelId}`, {
              parent_id: l.category_id,
              lock_permissions: false,
            });
            if (!r.ok) throw new Error(explain(r.status, r.data, `moving #${kind} back`));
            fixed.push(`#${kind}'s place in its category`);
          }
          if (!isPrivate(channel.data, job.guildId)) {
            await putOverwrites(env, channelId, overwrites(job.guildId, app, roles));
            fixed.push(`#${kind}'s privacy`);
          }
          const before = await webhookUrl(env.DB, env.GITNOTIFY_MASTER_KEY, job.guildId, channelId);
          const alive = before ? await describeWebhook(before) : undefined;
          if (!alive) {
            await ensureWebhook(env, job.guildId, channelId);
            fixed.push(`webhook for #${kind}`);
          } else if (await ensureAvatar(env, alive)) fixed.push(`GitNotify's picture on #${kind}`);
          continue;
        }
        if (channel?.status === 403) lostAccess(`#${kind}`);
        // The channel is gone: forget it, and let build() recreate it (same name, same recorded access).
        await env.DB.prepare(`UPDATE discord_layouts SET ${column} = NULL WHERE guild_id = ? AND repo_id = ?`)
          .bind(job.guildId, l.repo_id)
          .run();
        fixed.push(`#${kind}`);
      }
      if (fixed.length)
        await build(
          env,
          job.guildId,
          { repoId: l.repo_id, fullName: l.full_name ?? String(l.repo_id) },
          l.layout as "repo" | "shared",
          JSON.parse(l.roles) as string[],
        );
      lines.push(
        fixed.length
          ? `🔧 ${md(l.full_name ?? String(l.repo_id))}: restored ${fixed.join(", ")}`
          : `✅ ${md(l.full_name ?? String(l.repo_id))}: fine`,
        ...(hidden.length
          ? [
              `-# GitNotify could no longer see the old ${hidden.join(", ")} (removing it from a server removes its access to private channels), so it made new ones. Delete the old ones.`,
            ]
          : []),
      );
    } catch (e) {
      if (e instanceof Error && e.name === "RetryLater") throw e;
      if (e instanceof LostAccess) {
        await env.DB.prepare(
          "UPDATE discord_routes SET paused = 1, needs_repair = 1 WHERE guild_id = ? AND repo_id = ?",
        )
          .bind(job.guildId, l.repo_id)
          .run();
        lines.push(`⚠️ ${md(l.full_name ?? String(l.repo_id))}: GitNotify lost access to its channels`);
        continue;
      }
      lines.push(`❌ ${md(l.full_name ?? String(l.repo_id))}: ${md(String((e as Error).message), 200)}`);
    }
  }
  const { results: handMade } = await env.DB.prepare(
    `SELECT DISTINCT s.full_name FROM discord_routes r LEFT JOIN repo_settings s ON s.repo_id = r.repo_id
     WHERE r.guild_id = ? AND r.needs_repair = 1 AND NOT EXISTS (SELECT 1 FROM discord_layouts l WHERE l.guild_id = r.guild_id AND l.repo_id = r.repo_id)`,
  )
    .bind(job.guildId)
    .all<{ full_name: string | null }>();
  for (const h of handMade)
    lines.push(
      `⚠️ ${md(h.full_name ?? "?")}: channels made by hand; re-add its webhook (not created by /setup)`,
    );
  await audit(env.DB, job.token ? `discord:${job.userId}` : "gitnotify", "repair", job.guildId);
  console.log({
    msg: "repair",
    guild: job.guildId,
    outcome: lines.some((l) => l.startsWith("❌")) ? "partial" : "done",
  });
  if (!job.token) return;
  await editOriginal(
    env,
    job.token,
    text(
      "GitNotify repair",
      lines.length ? lines : ["Nothing set up by `/setup` in this server yet."],
      colours.neutral,
    ),
  );
}

class LostAccess extends Error {}

// ── Helpers ────────────────────────────────────────────────────────────────────────────────────────────────

async function loadSession(db: D1Database, id: string): Promise<Session | undefined> {
  const r = await db
    .prepare("SELECT * FROM setup_sessions WHERE id = ? AND expires_at > ?")
    .bind(id, Date.now())
    .first<{
      id: string;
      guild_id: string;
      discord_user_id: string;
      repos: string;
      roles: string;
      layout: string;
      status: string;
      mode: string;
    }>();
  if (!r) return undefined;
  return {
    id: r.id,
    guildId: r.guild_id,
    userId: r.discord_user_id,
    repos: JSON.parse(r.repos) as number[],
    roles: JSON.parse(r.roles) as string[],
    layout: r.layout === "shared" ? "shared" : "repo",
    status: r.status,
    mode: r.mode === "access" ? "access" : "setup",
  };
}

function text(
  heading: string,
  lines: string[],
  accent: number = colours.neutral,
  links: { label: string; url: string }[] = [],
) {
  const components: unknown[] = [{ type: 10, content: [`### ${heading}`, ...lines].join("\n") }];
  if (links.length)
    components.push({
      type: 1,
      components: links.map((l) => ({ type: 2, style: 5, label: l.label, url: l.url })),
    });
  return { components: [{ type: 17, accent_color: accent, components }], allowed_mentions: { parse: [] } };
}

const reply = (data: ReturnType<typeof text>) => ({
  type: 4 as const,
  data: { ...data, flags: EPHEMERAL | V2 },
});
const update = (data: ReturnType<typeof text> | Awaited<ReturnType<typeof wizard>>) => ({
  type: 7 as const,
  data,
});
