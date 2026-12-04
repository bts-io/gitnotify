import { DurableObject } from "cloudflare:workers";
import { deliverToGuild } from "./deliver";

/**
 * One per Discord server: serialises and paces that server's card posts and edits, so a 429 (or an outage) in one
 * server never holds up another. "Entity X changed" marks it pending; an alarm a moment later delivers every pending
 * entity once, from the latest state, which folds a burst of changes into a single edit.
 */

const DEBOUNCE_MS = 1000;

export class GuildDO extends DurableObject<Env> {
  /** Marks an entity pending for this server; the next alarm delivers it. */
  async sync(guildId: string, entity: string, repoId: number): Promise<void> {
    const seq = ((await this.ctx.storage.get<number>("seq")) ?? 0) + 1;
    await this.ctx.storage.put({ guild: guildId, seq, [`p:${entity}`]: { repoId, seq } });
    if ((await this.ctx.storage.getAlarm()) === null)
      await this.ctx.storage.setAlarm(Date.now() + DEBOUNCE_MS);
  }

  override async alarm(): Promise<void> {
    const guildId = await this.ctx.storage.get<string>("guild");
    if (!guildId) return;
    const pending = await this.ctx.storage.list<{ repoId: number; seq: number }>({ prefix: "p:" });
    let waitMs = 0;
    for (const [key, mark] of pending) {
      const entity = key.slice(2);
      const log = { msg: "card", entity, guild: guildId };
      try {
        const result = await deliverToGuild(this.env, guildId, entity, mark.repoId, log);
        if (result.outcome === "retry") {
          // Discord asked this server to slow down: the rest would hit the same wall, so wait and resume.
          waitMs = Math.max(1000, Math.ceil((result.after ?? 30) * 1000));
          break;
        }
      } catch (e) {
        console.error({ ...log, outcome: "error", error: String(e) });
        waitMs = 30_000;
        break;
      }
      // Done, unless it changed again while we were delivering (then the next alarm delivers the newer state).
      const now = await this.ctx.storage.get<{ seq: number }>(key);
      if (now?.seq === mark.seq) await this.ctx.storage.delete(key);
    }
    const left = await this.ctx.storage.list({ prefix: "p:", limit: 1 });
    if (left.size) await this.ctx.storage.setAlarm(Date.now() + (waitMs || DEBOUNCE_MS));
  }
}
