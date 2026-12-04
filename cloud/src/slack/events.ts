import type { Context } from "hono";
import { markWorkspaceRemoved } from "./store";
import { verifySlackRequest } from "./verify";

type SlackEnvelope = {
  type?: string;
  challenge?: string;
  team_id?: string;
  event?: { type?: string; tokens?: { bot?: unknown; oauth?: unknown } };
};

/** Slack's Events API: the URL check, and the two events that mean GitNotify was removed from a workspace. */
export async function handleSlackEvents(c: Context<{ Bindings: Env }>) {
  const secret = c.env.SLACK_SIGNING_SECRET;
  if (!secret) return c.json({ error: "not configured" }, 503);
  const raw = await c.req.arrayBuffer();
  // The signature comes first, url_verification included.
  const ok = await verifySlackRequest(
    secret,
    c.req.header("x-slack-signature"),
    c.req.header("x-slack-request-timestamp"),
    raw,
  );
  if (!ok) {
    console.warn({ msg: "slack-event", outcome: "bad-signature" });
    return c.json({ error: "invalid request signature" }, 401);
  }
  let body: SlackEnvelope;
  try {
    body = JSON.parse(new TextDecoder().decode(raw)) as SlackEnvelope;
  } catch {
    return c.json({ error: "invalid JSON" }, 400);
  }
  if (body.type === "url_verification") return c.json({ challenge: body.challenge ?? "" });
  if (body.type !== "event_callback") return c.body(null, 200);

  const kind = body.event?.type ?? "?";
  const team = body.team_id ?? "";
  let outcome = "noted";
  const bot = body.event?.tokens?.bot;
  const botRevoked = kind === "tokens_revoked" && Array.isArray(bot) && bot.length > 0;
  if (team && (kind === "app_uninstalled" || botRevoked)) {
    // Idempotent, so Slack's retries and the two events in either order are harmless.
    await markWorkspaceRemoved(c.env.DB, team);
    outcome = "removed";
  }
  console.log({ msg: "slack-event", event: kind, team, outcome });
  return c.body(null, 200);
}
