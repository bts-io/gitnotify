import { Hono } from "hono";
import { audit } from "../shared/audit";
import { queueDueSlackDigests } from "./digest";

/** The existing /admin middleware checks ADMIN_TOKEN before these routes run. */
export const slackAdmin = new Hono<{ Bindings: Env }>();

slackAdmin.post("/slack/digests/run", async (c) => {
  const { teamId } = await c.req.json<{ teamId?: string }>().catch(() => ({ teamId: undefined }));
  if (!teamId || !/^[TE][A-Z0-9]{2,30}$/.test(teamId)) return c.json({ error: "teamId is required" }, 400);
  const now = Date.now();
  await c.env.DB.prepare("UPDATE slack_digests SET next_at = ? WHERE team_id = ? AND via != 'off'")
    .bind(now, teamId)
    .run();
  const queued = await queueDueSlackDigests(c.env, now);
  await audit(c.env.DB, "admin", "digests.run", teamId);
  return c.json({ queued }, 202);
});
