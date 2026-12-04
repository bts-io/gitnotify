import { DurableObject } from "cloudflare:workers";
import { deliverToWorkspace } from "./deliver";

/** One workspace's burst folding and retries never hold up another workspace. */
const DEBOUNCE_MS = 1000;

export class SlackWorkspaceDO extends DurableObject<Env> {
  async sync(teamId: string, entity: string, repoId: number): Promise<void> {
    const seq = ((await this.ctx.storage.get<number>("seq")) ?? 0) + 1;
    await this.ctx.storage.put({ team: teamId, seq, [`p:${entity}`]: { repoId, seq } });
    if ((await this.ctx.storage.getAlarm()) === null)
      await this.ctx.storage.setAlarm(Date.now() + DEBOUNCE_MS);
  }

  override async alarm(): Promise<void> {
    const teamId = await this.ctx.storage.get<string>("team");
    if (!teamId) return;
    const pending = await this.ctx.storage.list<{ repoId: number; seq: number }>({ prefix: "p:" });
    let waitMs = 0;
    for (const [key, mark] of pending) {
      const entity = key.slice(2);
      const log = { msg: "card", entity, team: teamId };
      try {
        const result = await deliverToWorkspace(this.env, teamId, entity, mark.repoId, log);
        if (result.outcome === "retry") {
          // The rest of this workspace would hit the same limit. Resume it after Slack's wait.
          waitMs = Math.max(1000, Math.ceil((result.after ?? 30) * 1000));
          break;
        }
      } catch {
        // Exception messages can contain remote content. Keep logs to ids and a fixed outcome.
        console.error({ ...log, outcome: "error" });
        waitMs = 30_000;
        break;
      }
      // Keep a newer mark if another sync arrived while the card was being sent.
      const now = await this.ctx.storage.get<{ seq: number }>(key);
      if (now?.seq === mark.seq) await this.ctx.storage.delete(key);
    }
    const left = await this.ctx.storage.list({ prefix: "p:", limit: 1 });
    if (left.size) await this.ctx.storage.setAlarm(Date.now() + (waitMs || DEBOUNCE_MS));
  }
}
