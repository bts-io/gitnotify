/** One row in the audit trail. Shared by every platform. */
export async function audit(
  db: D1Database,
  actor: string,
  action: string,
  subject: string,
  now = Date.now(),
) {
  await db
    .prepare("INSERT INTO audit (at, actor, action, subject) VALUES (?, ?, ?, ?)")
    .bind(now, actor, action, subject)
    .run();
}
