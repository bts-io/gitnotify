import type { Context } from "hono";
import type { FactJob, IntentJob, Job } from "../queue";
import { audit } from "../shared/audit";
import {
  changeIncidentOwner,
  incidentById,
  ownershipFollowUps,
  parseOwnershipId as parseCustomId,
} from "../shared/ownership";
import { type CommandInteraction, forgetMe, handleCommand } from "./commands";
import { timeZones } from "./digest";
import { colours, message } from "./message";
import { onSetupComponent } from "./setup";
import { type Person, personByDiscord, routesForRepo } from "./store";
import { verifyInteraction } from "./verify";

/**
 * Discord's interactions endpoint. For now it does one thing: who owns a CI or deploy incident. A click can make the
 * clicker the owner or hand it to someone linked in the same server. It cannot write to GitHub, approve, re-run or
 * deploy. Nothing is read before the Ed25519 signature verifies.
 */

const PING = 1;
const APPLICATION_COMMAND = 2;
const MESSAGE_COMPONENT = 3;
const AUTOCOMPLETE = 4;
const AUTOCOMPLETE_RESULT = 8;
const PONG = 1;
const CHANNEL_MESSAGE = 4;
const EPHEMERAL = 1 << 6;

export { parseOwnershipId as parseCustomId } from "../shared/ownership";

type Interaction = {
  id: string;
  type: number;
  guild_id?: string;
  data?: { custom_id?: string };
  member?: { user?: { id?: string } };
  user?: { id?: string };
};

export async function handleInteraction(c: Context<{ Bindings: Env }>) {
  const publicKey = c.env.DISCORD_PUBLIC_KEY;
  if (!publicKey) return c.json({ error: "not configured" }, 503);
  const raw = await c.req.arrayBuffer();
  const ok = await verifyInteraction(
    publicKey,
    c.req.header("x-signature-ed25519"),
    c.req.header("x-signature-timestamp"),
    raw,
  );
  if (!ok) {
    console.warn({ msg: "interaction", outcome: "bad-signature" });
    return c.json({ error: "invalid request signature" }, 401);
  }
  let body: Interaction;
  try {
    body = JSON.parse(new TextDecoder().decode(raw)) as Interaction;
  } catch {
    return c.json({ error: "invalid JSON" }, 400);
  }
  if (body.type === PING) return c.json({ type: PONG });
  if (body.type === AUTOCOMPLETE) {
    // Only the digest's time zone is autocompleted; whatever is typed is matched against the runtime's zone list.
    const typed = (
      body as unknown as { data?: { options?: { options?: { focused?: boolean; value?: string }[] }[] } }
    ).data?.options?.[0]?.options?.find((o) => o.focused)?.value;
    return c.json({ type: AUTOCOMPLETE_RESULT, data: { choices: timeZones(String(typed ?? "")) } });
  }
  if (body.type === APPLICATION_COMMAND) {
    const response = await handleCommand(c.env, body as unknown as CommandInteraction);
    console.log({
      msg: "interaction",
      interaction: body.id,
      guild: body.guild_id,
      command: (body as CommandInteraction).data?.name,
      outcome: "answered",
    });
    return c.json(response);
  }
  if (body.type !== MESSAGE_COMPONENT) return c.json({ error: "unsupported interaction" }, 400);
  if (body.data?.custom_id?.startsWith("setup:")) return c.json(await onSetupComponent(c.env, body as never));
  if (body.data?.custom_id?.startsWith("forget:")) {
    const [, answer, ...rest] = body.data.custom_id.split(":");
    const owner = rest.join(":");
    const who = body.member?.user?.id ?? body.user?.id;
    if (!body.guild_id || !owner || who !== owner)
      return c.json({
        type: 4,
        data: {
          content: "Only the person who ran `/forget-me` can answer this.",
          flags: 64,
          allowed_mentions: { parse: [] },
        },
      });
    const done =
      answer === "yes"
        ? await forgetMe(c.env, body.guild_id, owner)
        : message({
            accent: colours.neutral,
            heading: "GitNotify",
            lines: ["Nothing removed."],
            buttons: [],
          });
    console.log({
      msg: "interaction",
      interaction: body.id,
      guild: body.guild_id,
      action: `forget:${answer}`,
      outcome: "answered",
    });
    return c.json({ type: 7, data: { components: done.components, allowed_mentions: { parse: [] } } });
  }

  const reply = (content: string) =>
    c.json({ type: CHANNEL_MESSAGE, data: { content, flags: EPHEMERAL, allowed_mentions: { parse: [] } } });
  const parsed = parseCustomId(body.data?.custom_id ?? "");
  const log = { msg: "interaction", interaction: body.id, action: parsed?.action, incident: parsed?.id };
  if (!parsed) {
    console.warn({ ...log, outcome: "bad-custom-id" });
    return reply("This button isn't recognised.");
  }
  const row = await incidentById(c.env.DB, parsed.id);
  if (row?.status !== "open") {
    console.log({ ...log, outcome: "not-open" });
    return reply("This incident is already resolved, so there's nothing to own.");
  }

  // Who clicked, as a GitHub user: linked in this server, or (a click in a DM) in a server that follows the repo.
  const discordUserId = body.member?.user?.id ?? body.user?.id;
  const guilds = body.guild_id
    ? [body.guild_id]
    : [...new Set((await routesForRepo(c.env.DB, row.repo_id)).map((r) => r.guildId))];
  let clicker: Person | undefined;
  let guildId: string | undefined;
  for (const g of guilds) {
    clicker = discordUserId ? await personByDiscord(c.env.DB, g, discordUserId) : undefined;
    if (clicker) {
      guildId = g;
      break;
    }
  }
  if (!clicker || !guildId) {
    console.warn({ ...log, outcome: "not-allowed" });
    return reply("Only people linked to GitNotify in this server can change who owns an incident.");
  }
  // The server must actually follow this repository, or its people have no say over the incident.
  const follows = (await routesForRepo(c.env.DB, row.repo_id)).some((r) => r.guildId === guildId);
  if (!follows) return reply("This server doesn't follow that repository.");

  let newOwner = clicker.githubLogin;
  if (parsed.action === "give") {
    const target = await c.env.DB.prepare(
      "SELECT github_login FROM discord_people WHERE guild_id = ? AND lower(github_login) = lower(?)",
    )
      .bind(guildId, parsed.to)
      .first<{ github_login: string }>();
    if (!target) return reply("That person isn't linked in this server.");
    newOwner = target.github_login;
  }

  const fresh = await changeIncidentOwner(c.env.DB, row, newOwner);
  if (!fresh) return reply("This incident is already resolved, so there's nothing to own.");
  await audit(c.env.DB, `discord:${discordUserId}`, "incident.owner", `${row.id}:${newOwner}`);

  const out = ownershipFollowUps(fresh, { interaction: body.id, clicker: clicker.githubLogin, newOwner });
  const tag = { deliveryId: `own:${body.id}`, event: "interaction", repo: fresh.repo };
  const jobs: Job[] = [
    ...out.facts.map((f): FactJob => ({ ...tag, type: "fact", ...f })),
    ...out.intents.map((intent): IntentJob => ({ ...tag, type: "intent", intent })),
  ];
  try {
    await c.env.NOTIFY.sendBatch(jobs.map((j) => ({ body: j, contentType: "json" as const })));
  } catch (e) {
    console.error({ ...log, outcome: "enqueue-failed", error: String(e) });
  }
  console.log({ ...log, guild: guildId, outcome: "owner-changed" });
  const what = row.kind === "ci" ? `CI on ${row.scope}` : (row.label ?? `the ${row.scope} deploy`);
  return reply(
    newOwner === clicker.githubLogin
      ? `🔧 You own ${what} now. The cards will update in a moment.`
      : `👉 Handed ${what} to ${newOwner}; they'll get a DM if they're linked.`,
  );
}
