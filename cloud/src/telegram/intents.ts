import type { IncidentInfo, Intent } from "../core/types";
import { card, code, type TelegramMessage } from "./cards";
import {
  branches,
  commitButton,
  label,
  plural,
  since,
  size,
  type TelegramRenderOptions,
  telegramOwnershipButtons,
} from "./render";
import { html } from "./text";

export function renderTelegramIntent(intent: Intent, opts: TelegramRenderOptions = {}): TelegramMessage {
  switch (intent.kind) {
    case "review_requested": {
      const pr = intent.pr;
      return card({
        heading: `🟡 Review requested: #${pr.number}`,
        lines: [
          `<b>${html(pr.title)}</b>`,
          `${html(pr.author)} → ${html(intent.to.login)} · ${branches(pr)}${size(pr)}`,
        ],
        footer: html(intent.repo.fullName),
        buttons: [
          { label: "Review changes", url: `${pr.url}/files` },
          { label: "Open PR", url: pr.url },
        ],
      });
    }
    case "review_result": {
      const pr = intent.pr;
      if (intent.state === "approved")
        return card({
          heading: `✅ Approved: #${pr.number}`,
          lines: [`<b>${html(pr.title)}</b>`, `by ${html(intent.reviewer)}`],
          footer: html(intent.repo.fullName),
          buttons: [{ label: "Open PR", url: pr.url }],
        });
      return card({
        heading: `🔴 Changes requested: #${pr.number}`,
        lines: [
          `<b>${html(pr.title)}</b>`,
          `by ${html(intent.reviewer)}`,
          ...(intent.said ? [`<blockquote>${html(intent.said, 300)}</blockquote>`] : []),
        ],
        footer: html(intent.repo.fullName),
        buttons: [
          { label: "Open review", url: intent.reviewUrl },
          { label: "Open PR", url: pr.url },
        ],
      });
    }
    case "incident_opened": {
      const { incident: i, run } = intent;
      const failed = intent.failedJobs.map(
        (j) => `❌ <b>${html(j.name, 80)}</b>${j.step ? ` · failed at “${html(j.step, 80)}”` : ""}`,
      );
      const buttons = [
        { label: "View run", url: run.url },
        ...(i.prUrl ? [{ label: `Open PR #${i.pr}`, url: i.prUrl }] : []),
        ...commitButton(run).filter((b) => !b.label.startsWith("Open PR")),
      ];
      const runLine = `run #${run.number ?? "?"}${run.commitKnown === false ? "" : ` · ${code(run.sha.slice(0, 7))}${run.commit ? ` ${html(run.commit, 120)}` : ""}`}`;
      if (intent.role === "author")
        return card({
          heading: `🔴 Your PR #${i.pr} broke ${label(i)}`,
          lines: [
            `run #${run.number ?? "?"} · owner: <b>${i.owner ? html(i.owner) : "unknown"}</b> (merged it)`,
            ...failed,
          ],
          footer: html(intent.repo.fullName),
          buttons,
        });
      return card({
        heading: `🔴 ${label(i)} failed: you own this`,
        lines: [
          runLine,
          ...(from(i) ? [from(i)] : []),
          ...failed,
          "<i>Fix it or hand it back. The incident closes itself on the next green run.</i>",
        ],
        footer: html(intent.repo.fullName),
        buttons,
        actions: opts.interactive
          ? telegramOwnershipButtons({ ...i, status: "open" }, opts.people ?? [])
          : [],
      });
    }
    case "incident_handed": {
      const i = intent.incident;
      return card({
        heading: `👉 ${html(intent.by)} handed you: ${label(i)}`,
        lines: [
          `${plural(i.failures, "failed run")} since run #${i.firstNumber ?? "?"}`,
          ...(i.pr ? [`from #${i.pr}${i.author ? ` by ${html(i.author)}` : ""}`] : []),
          `<i>Fix it or hand it on. It closes itself on the next green run of ${i.kind === "ci" ? code(i.scope) : html(i.scope)}.</i>`,
        ],
        footer: html(intent.repo.fullName),
        buttons: i.prUrl ? [{ label: `Open PR #${i.pr}`, url: i.prUrl }] : [],
        actions: opts.interactive
          ? telegramOwnershipButtons({ ...i, status: "open" }, opts.people ?? [])
          : [],
      });
    }
    case "incident_resolved": {
      const { incident: i, run } = intent;
      const took = i.resolvedAt ? since(i.openedAt, i.resolvedAt) : undefined;
      return card({
        heading: `✅ Resolved: ${label(i)}`,
        lines: [
          `fixed by run #${run.number ?? "?"} · ${plural(i.failures, "failed run")}${took ? ` · broken for ${took}` : ""}`,
        ],
        footer: html(intent.repo.fullName),
        buttons: [{ label: "View run", url: run.url }],
      });
    }
  }
}

function from(i: IncidentInfo): string {
  if (i.pr)
    return `from #${i.pr}${i.author ? ` by ${html(i.author)}` : ""}${i.merger ? `, merged by ${html(i.merger)}` : ""}`;
  return i.owner ? `pushed by ${html(i.owner)}` : "";
}
