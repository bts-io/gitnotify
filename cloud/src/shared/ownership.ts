import { type IncidentRow, info, type Outcome, prLine, view } from "../core/incidents";
import { type EntityFact, type Intent, runEntity } from "../core/types";

export type Ownership = { action: "take"; id: number } | { action: "give"; to: string; id: number };

/** `own:take:<incident id>` or `own:give:<github login>:<incident id>`, anything else is refused. */
export function parseOwnershipId(customId: string): Ownership | undefined {
  const take = /^own:take:(\d{1,12})$/.exec(customId);
  if (take?.[1]) return { action: "take", id: Number(take[1]) };
  const give = /^own:give:([A-Za-z0-9-]{1,39}):(\d{1,12})$/.exec(customId);
  if (give?.[1] && give[2]) return { action: "give", to: give[1], id: Number(give[2]) };
  return undefined;
}

export async function incidentById(db: D1Database, id: number): Promise<IncidentRow | null> {
  return db.prepare("SELECT * FROM incidents WHERE id = ?").bind(id).first<IncidentRow>();
}

/** The caller proves the actor and target are linked in a chat that follows this repository. */
export async function changeIncidentOwner(
  db: D1Database,
  row: IncidentRow,
  newOwner: string,
  now = Date.now(),
): Promise<IncidentRow | undefined> {
  const updated = await db
    .prepare("UPDATE incidents SET owner = ?, updated_at = ? WHERE id = ? AND status = 'open'")
    .bind(newOwner, now, row.id)
    .run();
  if (updated.meta.changes === 0) return undefined;
  return { ...row, owner: newOwner };
}

/** Updated incident on the failed runs' state, a PR timeline line, and an intent for a new owner who didn't click. */
export function ownershipFollowUps(
  row: IncidentRow,
  ctx: { interaction: string; clicker: string; newOwner: string },
): Omit<Outcome, "view"> {
  const deliveryId = `own:${ctx.interaction}`;
  const v = view(row);
  const facts: EntityFact[] = [];
  const intents: Intent[] = [];
  for (const runKey of new Set([row.first_run, row.last_run])) {
    const [, repoId, runId, attempt] = runKey.split(":");
    facts.push({
      entity: runEntity(Number(repoId), Number(runId), Number(attempt)),
      repoId: Number(repoId),
      runId: Number(runId),
      attempt: Number(attempt),
      fact: { kind: "run", id: `${deliveryId}:${runKey}`, at: Date.now(), incident: v },
    });
  }
  for (const f of prLine(row, `${deliveryId}:pr`, {
    type: "incident_owner",
    kind: row.kind,
    scope: row.scope,
    ...(row.label ? { label: row.label } : {}),
    by: ctx.clicker,
    to: ctx.newOwner,
  }))
    facts.push(f);
  if (ctx.newOwner.toLowerCase() !== ctx.clicker.toLowerCase()) {
    const intent: Intent = {
      kind: "incident_handed",
      key: `${deliveryId}:handed`,
      to: { login: ctx.newOwner },
      repo: { id: row.repo_id, fullName: row.repo },
      by: ctx.clicker,
      incident: info(row),
    };
    intents.push(intent);
  }
  return { facts, intents };
}
