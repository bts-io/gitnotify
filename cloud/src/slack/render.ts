import { type PrEvent, type PrSnapshot, type PrState, prPhase, type ReviewerState } from "../core/pr";
import {
  duration,
  FAILED,
  type IncidentView,
  type JobSnapshot,
  type RunSnapshot,
  type RunState,
  runVisible,
} from "../core/run";
import { COLOURS, card, code, type SlackMessage, when } from "./blocks";
import { type SlackRenderOptions, slackOwnershipActions } from "./intents";
import { mrkdwn } from "./text";

/** Slack carries Discord's facts, with metadata in small grey context blocks. */
const MAX_JOBS = 30;
const REVIEWER_EMOJI: Record<ReviewerState, string> = {
  requested: "🟡",
  approved: "✅",
  changes_requested: "🔴",
  commented: "💬",
  dismissed: "⚪",
};

export function renderSlackPr(s: PrState): SlackMessage {
  const { pr } = s;
  const phase = prPhase(s);
  const names = (list: string[]) => list.map((l) => mrkdwn(l)).join(", ");
  const look: { emoji: string; color: string; status: string } =
    phase.phase === "merged"
      ? {
          emoji: "🟣",
          color: COLOURS.merged,
          status: `merged into ${code(pr.base)}${phase.by ? ` by ${mrkdwn(phase.by)}` : ""}`,
        }
      : phase.phase === "closed"
        ? { emoji: "⚫", color: COLOURS.cancelled, status: "closed" }
        : phase.phase === "draft"
          ? { emoji: "⚪", color: COLOURS.neutral, status: "draft" }
          : phase.phase === "changes_requested"
            ? { emoji: "🔴", color: COLOURS.failure, status: `changes requested by ${names(phase.by)}` }
            : phase.phase === "waiting"
              ? {
                  emoji: "🟡",
                  color: COLOURS.waiting,
                  status: `waiting for review → ${[...phase.reviewers.map((r) => mrkdwn(r)), ...phase.teams.map((t) => `team ${mrkdwn(t)}`)].join(", ")}`,
                }
              : phase.phase === "approved"
                ? { emoji: "✅", color: COLOURS.success, status: `approved by ${names(phase.by)}` }
                : { emoji: "⚪", color: COLOURS.neutral, status: "open" };
  const size =
    pr.additions !== undefined && pr.deletions !== undefined
      ? ` · +${pr.additions} −${pr.deletions}${pr.changedFiles !== undefined ? ` · ${plural(pr.changedFiles, "file")}` : ""}${pr.commits !== undefined ? ` · ${plural(pr.commits, "commit")}` : ""}`
      : "";
  const reviewers = [
    ...Object.entries(s.reviewers).map(([login, r]) => `${REVIEWER_EMOJI[r.state]} ${mrkdwn(login)}`),
    ...s.teams.map((t) => `🟡 team ${mrkdwn(t)}`),
  ];
  const timeline = [
    ...(s.earlier > 0 ? [`_… ${s.earlier} earlier · full history on GitHub_`] : []),
    ...s.timeline.map((e) => `${when(e.at)} ${slackEventText(e.event)}`),
  ];
  const open = pr.status !== "merged" && pr.status !== "closed";
  return card({
    color: look.color,
    heading: `${look.emoji} #${pr.number} ${mrkdwn(pr.title, 150)}`,
    lines: [`*${look.status}*`],
    context: [
      `${mrkdwn(pr.author)} · ${code(pr.base)} ← ${code(pr.head)}${size}`,
      ...(reviewers.length ? [`Reviewers: ${reviewers.join(" · ")}`] : []),
    ],
    sections: timeline.length ? [timeline.join("\n")] : [],
    footer: mrkdwn(pr.repo),
    buttons: [
      ...(open ? [{ label: "Review changes", url: `${pr.url}/files` }] : []),
      { label: "Open PR", url: pr.url },
    ],
  });
}

/** One timeline event, escaped at the platform edge. */
export function slackEventText(e: PrEvent): string {
  switch (e.type) {
    case "opened":
      return e.draft ? `opened as a draft by ${mrkdwn(e.actor)}` : `opened by ${mrkdwn(e.actor)}`;
    case "ready":
      return `marked ready for review by ${mrkdwn(e.actor)}`;
    case "draft":
      return `converted to draft by ${mrkdwn(e.actor)}`;
    case "reopened":
      return `reopened by ${mrkdwn(e.actor)}`;
    case "pushed": {
      const total = e.commits !== undefined ? ` · ${plural(e.commits, "commit")} in total` : "";
      return `${mrkdwn(e.actor)} pushed ${e.sha ? code(e.sha.slice(0, 7)) : "new commits"}${total}`;
    }
    case "closed":
      return `closed by ${mrkdwn(e.actor)}`;
    case "merged":
      return `🟣 merged into ${code(e.base)}${e.by ? ` by ${mrkdwn(e.by)}` : ""}`;
    case "title":
      return `title changed by ${mrkdwn(e.actor)}`;
    case "review_requested":
      return e.team
        ? `review requested → team ${mrkdwn(e.team)}`
        : `review requested → *${mrkdwn(e.reviewer ?? "?")}*`;
    case "review_request_removed":
      return e.team
        ? `review request removed: team ${mrkdwn(e.team)}`
        : `review request removed: ${mrkdwn(e.reviewer ?? "?")}`;
    case "approved":
      return `✅ approved by *${mrkdwn(e.reviewer)}*`;
    case "changes_requested":
      return `🔴 changes requested by *${mrkdwn(e.reviewer)}*${e.said ? `: “${mrkdwn(e.said, 140)}”` : ""}`;
    case "commented":
      return e.said
        ? `💬 ${mrkdwn(e.reviewer)}: “${mrkdwn(e.said, 140)}”`
        : `💬 ${mrkdwn(e.reviewer)} left review comments`;
    case "dismissed":
      return `review by ${mrkdwn(e.reviewer)} dismissed`;
    case "incident_opened":
      return `🔴 broke ${label(e)}${e.run ? ` (run #${e.run})` : ""} · owner ${e.owner ? mrkdwn(e.owner) : "unknown"}`;
    case "incident_fixed":
      return `✅ fixed ${label(e)}${e.run ? ` (run #${e.run})` : ""}`;
    case "incident_owner":
      return e.by === e.to
        ? `🔧 ${mrkdwn(e.by)} took ${label(e)}`
        : `👉 ${mrkdwn(e.by)} handed ${label(e)} to ${mrkdwn(e.to)}`;
  }
}

export function label(i: { kind: "ci" | "deploy"; scope: string; label?: string | undefined }): string {
  return i.kind === "ci" ? `CI on ${code(i.scope)}` : mrkdwn(i.label ?? `deploy to ${i.scope}`, 120);
}

function runLook(run: RunSnapshot): { emoji: string; color: string; status: string } {
  if (run.status !== "completed") return { emoji: "🟡", color: COLOURS.waiting, status: "running" };
  const c = run.conclusion ?? "";
  if (c === "success") return { emoji: "🟢", color: COLOURS.success, status: "success" };
  if (FAILED.has(c)) return { emoji: "🔴", color: COLOURS.failure, status: c.replace(/_/g, " ") };
  return { emoji: "⚪", color: COLOURS.cancelled, status: mrkdwn(c.replace(/_/g, " ") || "finished") };
}

function jobLine(j: JobSnapshot): string {
  const name = `*${mrkdwn(j.name, 80)}*`;
  if (j.status === "completed") {
    const c = j.conclusion ?? "";
    const took = duration(j.startedAt, j.completedAt);
    if (c === "success") return `✅ ${name}${took ? ` · ${took}` : ""}`;
    if (c === "skipped") return `⏭️ ${name} · skipped`;
    if (FAILED.has(c))
      return `❌ ${name}${took ? ` · ${took}` : ""}${j.failedStep ? ` · failed at “${mrkdwn(j.failedStep, 80)}”` : ""}`;
    return `⏹️ ${name} · ${mrkdwn(c.replace(/_/g, " ") || "finished")}`;
  }
  if (j.status === "in_progress")
    return `⏳ ${name} · running${j.startedAt ? ` since ${when(j.startedAt)}` : ""}`;
  return `⏸️ ${name} · ${mrkdwn(j.status.replace(/_/g, " "))}`;
}

export function renderSlackRun(s: RunState, opts: SlackRenderOptions = {}): SlackMessage | undefined {
  if (!runVisible(s) || !s.run) return undefined;
  const run = s.run;
  const look = runLook(run);
  const jobs = Object.values(s.jobs).sort(
    (a, b) => (a.startedAt ?? a.seen) - (b.startedAt ?? b.seen) || a.name.localeCompare(b.name),
  );
  const shown = jobs.slice(0, MAX_JOBS);
  const jobLines = shown.map(jobLine);
  if (jobs.length > shown.length) jobLines.push(`_… ${jobs.length - shown.length} more jobs on GitHub_`);
  const meta = [
    ...(run.number !== undefined
      ? [`run #${run.number}${s.attempt > 1 ? ` · attempt ${s.attempt}` : ""}`]
      : []),
    ...(run.actor ? [`by ${mrkdwn(run.actor)}`] : []),
    ...(run.startedAt ? [`started ${when(run.startedAt)}`] : []),
    ...(run.status === "completed" && duration(run.startedAt, run.updatedAt)
      ? [`took ${duration(run.startedAt, run.updatedAt)}`]
      : []),
  ].join(" · ");
  const ok = run.status === "completed" && run.conclusion === "success";
  return card({
    color: look.color,
    heading:
      run.kind === "ci"
        ? `${look.emoji} CI on ${code(run.branch ?? "?")}`
        : `${look.emoji} ${mrkdwn(run.title, 150)}`,
    lines: [
      ...(run.kind === "ci" ? [`*${mrkdwn(run.title, 150)}*`] : []),
      `*${look.status}*`,
      ...(s.incident ? [incidentLine(s.incident, run)] : []),
    ],
    context: [meta, commitLine(run)].filter((l) => l !== ""),
    sections: jobLines.length ? [jobLines.join("\n")] : [],
    actions: opts.interactive && s.incident ? slackOwnershipActions(s.incident, opts.people ?? []) : [],
    footer: mrkdwn(run.repo),
    buttons: [
      { label: "View run", url: run.url },
      ...commitButton(run),
      ...(ok && run.kind === "deploy" && run.site ? [{ label: "Open site", url: run.site }] : []),
    ],
  });
}

function commitLine(run: RunSnapshot): string {
  if (run.commitKnown === false) return run.pr ? `from #${run.pr}` : "";
  const branch = run.branch && run.kind !== "ci" ? ` · ${code(run.branch)}` : "";
  return `${code(run.sha.slice(0, 7))}${run.commit ? ` ${mrkdwn(run.commit, 120)}` : ""}${branch}`;
}

export function commitButton(run: RunSnapshot): { label: string; url: string }[] {
  if (run.commitKnown === false)
    return run.pr
      ? [{ label: `Open PR #${run.pr}`, url: `https://github.com/${run.repo}/pull/${run.pr}` }]
      : [];
  return [{ label: "Commit", url: `https://github.com/${run.repo}/commit/${run.sha}` }];
}

function incidentLine(i: IncidentView, run: RunSnapshot): string {
  const from = i.pr
    ? ` · from #${i.pr}${i.author ? ` by ${mrkdwn(i.author)}` : ""}${i.merger && i.merger !== i.author ? `, merged by ${mrkdwn(i.merger)}` : ""}`
    : "";
  if (i.status === "resolved") {
    if (run.conclusion === "success")
      return `✅ *fixes* the failure since run #${i.firstFailure ?? "?"}${i.owner ? ` · owner was ${mrkdwn(i.owner)}` : ""}`;
    return `✅ *fixed* by run #${i.resolvedBy ?? "?"}${i.owner ? ` · owner ${mrkdwn(i.owner)}` : ""}${from}`;
  }
  const still = i.failures > 1 ? ` · still failing (${i.failures} failed runs)` : "";
  return `🔧 *owner: ${i.owner ? mrkdwn(i.owner) : "unknown"}*${from}${still}`;
}

export function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

export function branches(pr: PrSnapshot) {
  return `${code(pr.base)} ← ${code(pr.head)}`;
}

export function size(pr: PrSnapshot) {
  if (pr.additions === undefined || pr.deletions === undefined) return "";
  const files = pr.changedFiles === undefined ? "" : ` · ${plural(pr.changedFiles, "file")}`;
  return ` · +${pr.additions} −${pr.deletions}${files}`;
}

export function since(from: number, to: number): string {
  // Clocks disagree a little (GitHub's timestamps against ours): never show a negative age.
  const minutes = Math.max(0, Math.round((to - from) / 60000));
  if (minutes < 60) return `${minutes}m`;
  const h = Math.floor(minutes / 60);
  return h < 48 ? `${h}h ${minutes % 60}m` : `${Math.floor(h / 24)}d ${h % 24}h`;
}
