import { describe, expect, it, vi } from "vitest";
import { type DueDigest, queueScheduledDigests } from "../../src/shared/digest";

const now = Date.UTC(2026, 10, 17, 9);
const row: DueDigest = { id: 1, tz: "UTC", times: '["09:00", "21:00"]', next_at: now };

describe("shared digest scheduling", () => {
  it("queues the old slot once when overlapping callers compete to advance it", async () => {
    let nextAt = now;
    const advance = vi.fn(async (schedule: DueDigest, next: number) => {
      if (nextAt !== schedule.next_at) return false;
      nextAt = next;
      return true;
    });
    const enqueue = vi.fn(async () => {});
    const counts = await Promise.all([
      queueScheduledDigests([row], advance, enqueue, now + 60_000),
      queueScheduledDigests([row], advance, enqueue, now + 60_000),
    ]);
    expect(counts).toEqual([1, 0]);
    expect(nextAt).toBe(Date.UTC(2026, 10, 17, 21));
    expect(enqueue).toHaveBeenCalledExactlyOnceWith(row);
    expect(row.next_at).toBe(now);
  });

  it("advances from now after missed slots, rather than replaying every missed digest", async () => {
    const advance = vi.fn(async () => true);
    const enqueue = vi.fn(async () => {});
    expect(await queueScheduledDigests([row], advance, enqueue, now + 48 * 60 * 60 * 1000)).toBe(1);
    expect(advance).toHaveBeenCalledWith(row, Date.UTC(2026, 10, 19, 21));
    expect(enqueue).toHaveBeenCalledExactlyOnceWith(row);
  });

  it("propagates enqueue failures without processing subsequent schedules", async () => {
    const advance = vi.fn(async () => true);
    const enqueue = vi.fn(async () => {
      throw new Error("queue unavailable");
    });
    await expect(queueScheduledDigests([row, { ...row, id: 2 }], advance, enqueue, now)).rejects.toThrow(
      "queue unavailable",
    );
    expect(advance).toHaveBeenCalledTimes(1);
    expect(enqueue).toHaveBeenCalledTimes(1);
  });
});
