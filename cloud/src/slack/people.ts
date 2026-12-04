import { audit } from "../shared/audit";

export type SlackNotify = "dm" | "mention" | "off";
export type SlackPerson = {
  teamId: string;
  slackUserId: string;
  githubLogin: string;
  githubUserId?: number;
  notify: SlackNotify;
};
export const SLACK_USER_ID = /^[UW][A-Z0-9]{2,30}$/;

type PersonRow = {
  team_id: string;
  slack_user_id: string;
  github_login: string;
  github_user_id: number | null;
  notify: string;
};
const toPerson = (r: PersonRow): SlackPerson => ({
  teamId: r.team_id,
  slackUserId: r.slack_user_id,
  githubLogin: r.github_login,
  ...(r.github_user_id ? { githubUserId: r.github_user_id } : {}),
  notify: r.notify === "dm" || r.notify === "off" ? r.notify : "mention",
});

export async function saveSlackPerson(db: D1Database, p: SlackPerson, now = Date.now()): Promise<void> {
  await db.batch([
    db
      .prepare(`DELETE FROM slack_people WHERE team_id = ? AND slack_user_id != ?
      AND (lower(github_login) = lower(?) OR (? IS NOT NULL AND github_user_id = ?))`)
      .bind(p.teamId, p.slackUserId, p.githubLogin, p.githubUserId ?? null, p.githubUserId ?? null),
    db
      .prepare(`INSERT INTO slack_people (team_id, slack_user_id, github_login, github_user_id, notify, created_at)
      VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (team_id, slack_user_id) DO UPDATE SET
      github_login = excluded.github_login, github_user_id = excluded.github_user_id, notify = excluded.notify`)
      .bind(p.teamId, p.slackUserId, p.githubLogin, p.githubUserId ?? null, p.notify, now),
  ]);
}

export async function slackPersonByUser(
  db: D1Database,
  teamId: string,
  slackUserId: string,
): Promise<SlackPerson | undefined> {
  const row = await db
    .prepare("SELECT * FROM slack_people WHERE team_id = ? AND slack_user_id = ?")
    .bind(teamId, slackUserId)
    .first<PersonRow>();
  return row ? toPerson(row) : undefined;
}

export async function slackPersonFor(
  db: D1Database,
  teamId: string,
  gh: { login: string; id?: number },
): Promise<SlackPerson | undefined> {
  const row = await db
    .prepare(`SELECT * FROM slack_people WHERE team_id = ? AND
    ((? IS NOT NULL AND github_user_id = ?) OR lower(github_login) = lower(?))
    ORDER BY github_user_id IS NULL LIMIT 1`)
    .bind(teamId, gh.id ?? null, gh.id ?? null, gh.login)
    .first<PersonRow>();
  return row ? toPerson(row) : undefined;
}

export async function slackPeopleIn(db: D1Database, teamId: string): Promise<SlackPerson[]> {
  const { results } = await db
    .prepare("SELECT * FROM slack_people WHERE team_id = ?")
    .bind(teamId)
    .all<PersonRow>();
  return results.map(toPerson);
}

export async function setSlackNotify(
  db: D1Database,
  teamId: string,
  slackUserId: string,
  notify: SlackNotify,
): Promise<boolean> {
  const r = await db
    .prepare("UPDATE slack_people SET notify = ? WHERE team_id = ? AND slack_user_id = ?")
    .bind(notify, teamId, slackUserId)
    .run();
  return r.meta.changes === 1;
}

export async function forgetSlackPerson(
  db: D1Database,
  teamId: string,
  slackUserId: string,
): Promise<{ linked: number; records: number }> {
  const [linked, records, digests] = await db.batch([
    db.prepare("DELETE FROM slack_people WHERE team_id = ? AND slack_user_id = ?").bind(teamId, slackUserId),
    db
      .prepare("DELETE FROM sends WHERE target IN (?, ?, ?)")
      .bind(
        `slack-dm:${teamId}:${slackUserId}`,
        `slack-mention:${teamId}:${slackUserId}`,
        `slack-email:${teamId}:${slackUserId}`,
      ),
    db
      .prepare("DELETE FROM slack_digests WHERE team_id = ? AND kind = 'person' AND slack_user_id = ?")
      .bind(teamId, slackUserId),
  ]);
  await audit(db, `slack:${slackUserId}`, "person.forget", teamId);
  return { linked: linked!.meta.changes, records: records!.meta.changes + digests!.meta.changes };
}

export async function removeSlackGithubUser(
  db: D1Database,
  githubUserId: number,
  login: string,
): Promise<number> {
  const r = await db
    .prepare(
      "DELETE FROM slack_people WHERE github_user_id = ? OR (github_user_id IS NULL AND lower(github_login) = lower(?))",
    )
    .bind(githubUserId, login)
    .run();
  return r.meta.changes;
}
