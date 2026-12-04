import type { IncidentInfo, Intent } from "../core/types";
import { COLOURS, card, code, type SlackMessage } from "./blocks";
import { branches, commitButton, label, plural, since, size } from "./render";
import { mrkdwn } from "./text";

export type SlackRenderOptions = { interactive?: boolean; people?: string[] };
export type SlackAction = { label: string; actionId: string; primary?: boolean };

export function slackOwnershipActions(
  i: { id?: number; status: string; owner?: string; author?: string },
  people: string[],
): SlackAction[] {
  if (!i.id || i.status !== "open") return [];
  const owner = (i.owner ?? "").toLowerCase();
  return [
    { label: "🔧 I'll take it", actionId: `own:take:${i.id}`, primary: true },
    ...people
      .filter((p) => p.toLowerCase() !== owner)
      .slice(0, 4)
      .map((p) => ({
        label: `${p.toLowerCase() === (i.author ?? "").toLowerCase() ? "↩️ Hand back to" : "👉 Hand to"} ${p}`,
        actionId: `own:give:${p}:${i.id}`,
      })),
  ];
}

export function renderSlackIntent(intent: Intent, opts: SlackRenderOptions = {}): SlackMessage {
  switch (intent.kind) {
    case "review_requested": {
      const pr = intent.pr;
      return card({
        color: COLOURS.waiting,
        heading: `🟡 Review requested: #${pr.number}`,
        lines: [
          `*${mrkdwn(pr.title)}*`,
          `${mrkdwn(pr.author)} → ${mrkdwn(intent.to.login)} · ${branches(pr)}${size(pr)}`,
        ],
        footer: mrkdwn(intent.repo.fullName),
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
          color: COLOURS.success,
          heading: `✅ Approved: #${pr.number}`,
          lines: [`*${mrkdwn(pr.title)}*`, `by ${mrkdwn(intent.reviewer)}`],
          footer: mrkdwn(intent.repo.fullName),
          buttons: [{ label: "Open PR", url: pr.url }],
        });
      return card({
        color: COLOURS.failure,
        heading: `🔴 Changes requested: #${pr.number}`,
        lines: [
          `*${mrkdwn(pr.title)}*`,
          `by ${mrkdwn(intent.reviewer)}`,
          ...(intent.said ? [`> ${mrkdwn(intent.said, 300)}`] : []),
        ],
        footer: mrkdwn(intent.repo.fullName),
        buttons: [
          { label: "Open review", url: intent.reviewUrl },
          { label: "Open PR", url: pr.url },
        ],
      });
    }
    case "incident_opened": {
      const { incident: i, run } = intent;
      const failed = intent.failedJobs.map(
        (j) => `❌ *${mrkdwn(j.name, 80)}*${j.step ? ` · failed at “${mrkdwn(j.step, 80)}”` : ""}`,
      );
      const buttons = [
        { label: "View run", url: run.url },
        ...(i.prUrl ? [{ label: `Open PR #${i.pr}`, url: i.prUrl }] : []),
        ...commitButton(run).filter((b) => !b.label.startsWith("Open PR")),
      ];
      const runLine = `run #${run.number ?? "?"}${run.commitKnown === false ? "" : ` · ${code(run.sha.slice(0, 7))}${run.commit ? ` ${mrkdwn(run.commit, 120)}` : ""}`}`;
      if (intent.role === "author")
        return card({
          color: COLOURS.failure,
          heading: `🔴 Your PR #${i.pr} broke ${label(i)}`,
          lines: [
            `run #${run.number ?? "?"} · owner: *${i.owner ? mrkdwn(i.owner) : "unknown"}* (merged it)`,
            ...failed,
          ],
          footer: mrkdwn(intent.repo.fullName),
          buttons,
        });
      return card({
        color: COLOURS.failure,
        heading: `🔴 ${label(i)} failed: you own this`,
        lines: [
          runLine,
          ...(from(i) ? [from(i)] : []),
          ...failed,
          "_Fix it or hand it back. The incident closes itself on the next green run._",
        ],
        footer: mrkdwn(intent.repo.fullName),
        buttons,
        actions: opts.interactive ? slackOwnershipActions({ ...i, status: "open" }, opts.people ?? []) : [],
      });
    }
    case "incident_handed": {
      const i = intent.incident;
      return card({
        color: COLOURS.failure,
        heading: `👉 ${mrkdwn(intent.by)} handed you: ${label(i)}`,
        lines: [
          `${plural(i.failures, "failed run")} since run #${i.firstNumber ?? "?"}`,
          ...(i.pr ? [`from #${i.pr}${i.author ? ` by ${mrkdwn(i.author)}` : ""}`] : []),
          `_Fix it or hand it on. It closes itself on the next green run of ${i.kind === "ci" ? code(i.scope) : mrkdwn(i.scope)}._`,
        ],
        footer: mrkdwn(intent.repo.fullName),
        buttons: i.prUrl ? [{ label: `Open PR #${i.pr}`, url: i.prUrl }] : [],
        actions: opts.interactive ? slackOwnershipActions({ ...i, status: "open" }, opts.people ?? []) : [],
      });
    }
    case "incident_resolved": {
      const { incident: i, run } = intent;
      const took = i.resolvedAt ? since(i.openedAt, i.resolvedAt) : undefined;
      return card({
        color: COLOURS.success,
        heading: `✅ Resolved: ${label(i)}`,
        lines: [
          `fixed by run #${run.number ?? "?"} · ${plural(i.failures, "failed run")}${took ? ` · broken for ${took}` : ""}`,
        ],
        footer: mrkdwn(intent.repo.fullName),
        buttons: [{ label: "View run", url: run.url }],
      });
    }
  }
}

function from(i: IncidentInfo): string {
  if (i.pr)
    return `from #${i.pr}${i.author ? ` by ${mrkdwn(i.author)}` : ""}${i.merger ? `, merged by ${mrkdwn(i.merger)}` : ""}`;
  return i.owner ? `pushed by ${mrkdwn(i.owner)}` : "";
}
