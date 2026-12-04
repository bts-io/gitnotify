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
import type { IncidentInfo, Intent } from "../core/types";
import { type Card, code, colours, type DiscordMessage, md, message } from "./message";

/**
 * Discord's rendering of GitNotify core state: the live PR and run cards, and the DMs for intents. Pure. All text
 * from GitHub is escaped here, at the edge; core holds raw values.
 */

export type RenderOptions = {
  /** Interactive ownership buttons (app-owned webhooks + the interactions endpoint). */
  interactive?: boolean;
  /** GitHub logins linked in this server: who an incident can be handed to. */
  people?: string[];
};

const MAX_JOBS = 30;

// ── Pull request card ──────────────────────────────────────────────────────────────────────────────────────

const REVIEWER_EMOJI: Record<ReviewerState, string> = {
  requested: "🟡",
  approved: "✅",
  changes_requested: "🔴",
  commented: "💬",
  dismissed: "⚪",
};

export function renderPr(s: PrState): DiscordMessage {
  const { pr } = s;
  const phase = prPhase(s);
  const names = (list: string[]) => list.map((l) => md(l)).join(", ");
  const look: { emoji: string; accent: number; status: string } =
    phase.phase === "merged"
      ? {
          emoji: "🟣",
          accent: colours.merged,
          status: `merged into ${code(pr.base)}${phase.by ? ` by ${md(phase.by)}` : ""}`,
        }
      : phase.phase === "closed"
        ? { emoji: "⚫", accent: colours.cancelled, status: "closed" }
        : phase.phase === "draft"
          ? { emoji: "⚪", accent: colours.neutral, status: "draft" }
          : phase.phase === "changes_requested"
            ? { emoji: "🔴", accent: colours.failure, status: `changes requested by ${names(phase.by)}` }
            : phase.phase === "waiting"
              ? {
                  emoji: "🟡",
                  accent: colours.waiting,
                  status: `waiting for review → ${[...phase.reviewers.map((r) => md(r)), ...phase.teams.map((t) => `team ${md(t)}`)].join(", ")}`,
                }
              : phase.phase === "approved"
                ? { emoji: "✅", accent: colours.success, status: `approved by ${names(phase.by)}` }
                : { emoji: "⚪", accent: colours.neutral, status: "open" };
  const size =
    pr.additions !== undefined && pr.deletions !== undefined
      ? ` · +${pr.additions} −${pr.deletions}${pr.changedFiles !== undefined ? ` · ${plural(pr.changedFiles, "file")}` : ""}${pr.commits !== undefined ? ` · ${plural(pr.commits, "commit")}` : ""}`
      : "";
  const reviewers = [
    ...Object.entries(s.reviewers).map(([login, r]) => `${REVIEWER_EMOJI[r.state]} ${md(login)}`),
    ...s.teams.map((t) => `🟡 team ${md(t)}`),
  ];
  const timeline = [
    ...(s.earlier > 0 ? [`-# … ${s.earlier} earlier · full history on GitHub`] : []),
    ...s.timeline.map((e) => `<t:${Math.floor(e.at / 1000)}:R> ${eventText(e.event)}`),
  ];
  const open = pr.status !== "merged" && pr.status !== "closed";
  return message({
    accent: look.accent,
    heading: `${look.emoji} #${pr.number} ${md(pr.title, 150)}`,
    lines: [
      `**${look.status}**`,
      `${md(pr.author)} · ${code(pr.base)} ← ${code(pr.head)}${size}`,
      ...(reviewers.length ? [`Reviewers: ${reviewers.join(" · ")}`] : []),
    ],
    sections: timeline.length ? [timeline.join("\n")] : [],
    footer: md(pr.repo),
    buttons: [
      ...(open ? [{ label: "Review changes", url: `${pr.url}/files` }] : []),
      { label: "Open PR", url: pr.url },
    ],
  });
}

/** One timeline line. */
export function eventText(e: PrEvent): string {
  switch (e.type) {
    case "opened":
      return e.draft ? `opened as a draft by ${md(e.actor)}` : `opened by ${md(e.actor)}`;
    case "ready":
      return `marked ready for review by ${md(e.actor)}`;
    case "draft":
      return `converted to draft by ${md(e.actor)}`;
    case "reopened":
      return `reopened by ${md(e.actor)}`;
    case "pushed": {
      const total = e.commits !== undefined ? ` · ${plural(e.commits, "commit")} in total` : "";
      return `${md(e.actor)} pushed ${e.sha ? code(e.sha.slice(0, 7)) : "new commits"}${total}`;
    }
    case "closed":
      return `closed by ${md(e.actor)}`;
    case "merged":
      return `🟣 merged into ${code(e.base)}${e.by ? ` by ${md(e.by)}` : ""}`;
    case "title":
      return `title changed by ${md(e.actor)}`;
    case "review_requested":
      return e.team
        ? `review requested → team ${md(e.team)}`
        : `review requested → **${md(e.reviewer ?? "?")}**`;
    case "review_request_removed":
      return e.team
        ? `review request removed: team ${md(e.team)}`
        : `review request removed: ${md(e.reviewer ?? "?")}`;
    case "approved":
      return `✅ approved by **${md(e.reviewer)}**`;
    case "changes_requested":
      return `🔴 changes requested by **${md(e.reviewer)}**${e.said ? `: “${md(e.said, 140)}”` : ""}`;
    case "commented":
      return e.said
        ? `💬 ${md(e.reviewer)}: “${md(e.said, 140)}”`
        : `💬 ${md(e.reviewer)} left review comments`;
    case "dismissed":
      return `review by ${md(e.reviewer)} dismissed`;
    case "incident_opened":
      return `🔴 broke ${label(e)}${e.run ? ` (run #${e.run})` : ""} · owner ${e.owner ? md(e.owner) : "unknown"}`;
    case "incident_fixed":
      return `✅ fixed ${label(e)}${e.run ? ` (run #${e.run})` : ""}`;
    case "incident_owner":
      return e.by === e.to
        ? `🔧 ${md(e.by)} took ${label(e)}`
        : `👉 ${md(e.by)} handed ${label(e)} to ${md(e.to)}`;
  }
}

/** "CI on `main`" / "Deploy to production": how an incident's workflow and scope read. */
export function label(i: { kind: "ci" | "deploy"; scope: string; label?: string | undefined }): string {
  return i.kind === "ci" ? `CI on ${code(i.scope)}` : md(i.label ?? `deploy to ${i.scope}`, 120);
}

// ── Run card ───────────────────────────────────────────────────────────────────────────────────────────────

function runLook(run: RunSnapshot): { emoji: string; accent: number; status: string } {
  if (run.status !== "completed") return { emoji: "🟡", accent: colours.waiting, status: "running" };
  const c = run.conclusion ?? "";
  if (c === "success") return { emoji: "🟢", accent: colours.success, status: "success" };
  if (FAILED.has(c)) return { emoji: "🔴", accent: colours.failure, status: c.replace(/_/g, " ") };
  return { emoji: "⚪", accent: colours.cancelled, status: md(c.replace(/_/g, " ") || "finished") };
}

function jobLine(j: JobSnapshot): string {
  const name = `**${md(j.name, 80)}**`;
  if (j.status === "completed") {
    const c = j.conclusion ?? "";
    const took = duration(j.startedAt, j.completedAt);
    if (c === "success") return `✅ ${name}${took ? ` · ${took}` : ""}`;
    if (c === "skipped") return `⏭️ ${name} · skipped`;
    if (FAILED.has(c))
      return `❌ ${name}${took ? ` · ${took}` : ""}${j.failedStep ? ` · failed at “${md(j.failedStep, 80)}”` : ""}`;
    return `⏹️ ${name} · ${md(c.replace(/_/g, " ") || "finished")}`;
  }
  if (j.status === "in_progress")
    return `⏳ ${name} · running${j.startedAt ? ` since <t:${Math.floor(j.startedAt / 1000)}:R>` : ""}`;
  return `⏸️ ${name} · ${md(j.status.replace(/_/g, " "))}`;
}

/** "I'll take it" plus "Hand to X" for everyone else linked in this server; the author's button says "Hand back". */
export function ownershipActions(
  i: { id?: number; status: string; owner?: string; author?: string },
  people: string[],
): NonNullable<Card["actions"]> {
  if (!i.id || i.status !== "open") return [];
  const owner = (i.owner ?? "").toLowerCase();
  return [
    { label: "🔧 I'll take it", customId: `own:take:${i.id}`, primary: true },
    ...people
      .filter((p) => p.toLowerCase() !== owner)
      .slice(0, 4)
      .map((p) => ({
        label: `${p.toLowerCase() === (i.author ?? "").toLowerCase() ? "↩️ Hand back to" : "👉 Hand to"} ${p}`,
        customId: `own:give:${p}:${i.id}`,
      })),
  ];
}

export function renderRun(s: RunState, opts: RenderOptions = {}): DiscordMessage | undefined {
  if (!runVisible(s) || !s.run) return undefined;
  const run = s.run;
  const look = runLook(run);
  const jobs = Object.values(s.jobs).sort(
    (a, b) => (a.startedAt ?? a.seen) - (b.startedAt ?? b.seen) || a.name.localeCompare(b.name),
  );
  const shown = jobs.slice(0, MAX_JOBS);
  const jobLines = shown.map(jobLine);
  if (jobs.length > shown.length) jobLines.push(`-# … ${jobs.length - shown.length} more jobs on GitHub`);
  const meta = [
    `**${look.status}**`,
    ...(run.number !== undefined
      ? [`run #${run.number}${s.attempt > 1 ? ` · attempt ${s.attempt}` : ""}`]
      : []),
    ...(run.actor ? [`by ${md(run.actor)}`] : []),
    ...(run.startedAt ? [`started <t:${Math.floor(run.startedAt / 1000)}:R>`] : []),
    ...(run.status === "completed" && duration(run.startedAt, run.updatedAt)
      ? [`took ${duration(run.startedAt, run.updatedAt)}`]
      : []),
  ].join(" · ");
  const ok = run.status === "completed" && run.conclusion === "success";
  return message({
    accent: look.accent,
    heading:
      run.kind === "ci"
        ? `${look.emoji} CI on ${code(run.branch ?? "?")}`
        : `${look.emoji} ${md(run.title, 150)}`,
    lines: [
      ...(run.kind === "ci" ? [`**${md(run.title, 150)}**`] : []),
      meta,
      ...(s.incident ? [incidentLine(s.incident, run)] : []),
      commitLine(run),
    ].filter((l) => l !== ""),
    sections: jobLines.length ? [jobLines.join("\n")] : [],
    footer: md(run.repo),
    buttons: [
      { label: "View run", url: run.url },
      ...commitButton(run),
      ...(ok && run.kind === "deploy" && run.site ? [{ label: "Open site", url: run.site }] : []),
    ],
    actions: opts.interactive && s.incident ? ownershipActions(s.incident, opts.people ?? []) : [],
  });
}

/** The commit a run built, or, for a deploy started by CI (reported on the default branch), its PR. */
function commitLine(run: RunSnapshot): string {
  if (run.commitKnown === false) return run.pr ? `from #${run.pr}` : "";
  const branch = run.branch && run.kind !== "ci" ? ` · ${code(run.branch)}` : "";
  return `${code(run.sha.slice(0, 7))}${run.commit ? ` ${md(run.commit, 120)}` : ""}${branch}`;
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
    ? ` · from #${i.pr}${i.author ? ` by ${md(i.author)}` : ""}${i.merger && i.merger !== i.author ? `, merged by ${md(i.merger)}` : ""}`
    : "";
  if (i.status === "resolved") {
    if (run.conclusion === "success")
      return `✅ **fixes** the failure since run #${i.firstFailure ?? "?"}${i.owner ? ` · owner was ${md(i.owner)}` : ""}`;
    return `✅ **fixed** by run #${i.resolvedBy ?? "?"}${i.owner ? ` · owner ${md(i.owner)}` : ""}${from}`;
  }
  const still = i.failures > 1 ? ` · still failing (${i.failures} failed runs)` : "";
  return `🔧 **owner: ${i.owner ? md(i.owner) : "unknown"}**${from}${still}`;
}

// ── DMs for intents ────────────────────────────────────────────────────────────────────────────────────────

export function renderIntent(intent: Intent, opts: RenderOptions = {}): DiscordMessage {
  switch (intent.kind) {
    case "review_requested": {
      const pr = intent.pr;
      return message({
        accent: colours.waiting,
        heading: `🟡 Review requested: #${pr.number}`,
        lines: [
          `**${md(pr.title)}**`,
          `${md(pr.author)} → ${md(intent.to.login)} · ${branches(pr)}${size(pr)}`,
        ],
        footer: md(intent.repo.fullName),
        buttons: [
          { label: "Review changes", url: `${pr.url}/files` },
          { label: "Open PR", url: pr.url },
        ],
      });
    }
    case "review_result": {
      const pr = intent.pr;
      if (intent.state === "approved")
        return message({
          accent: colours.success,
          heading: `✅ Approved: #${pr.number}`,
          lines: [`**${md(pr.title)}**`, `by ${md(intent.reviewer)}`],
          footer: md(intent.repo.fullName),
          buttons: [{ label: "Open PR", url: pr.url }],
        });
      return message({
        accent: colours.failure,
        heading: `🔴 Changes requested: #${pr.number}`,
        lines: [
          `**${md(pr.title)}**`,
          `by ${md(intent.reviewer)}`,
          ...(intent.said ? [`> ${md(intent.said, 300)}`] : []),
        ],
        footer: md(intent.repo.fullName),
        buttons: [
          { label: "Open review", url: intent.reviewUrl },
          { label: "Open PR", url: pr.url },
        ],
      });
    }
    case "incident_opened": {
      const { incident: i, run } = intent;
      const failed = intent.failedJobs.map(
        (j) => `❌ **${md(j.name, 80)}**${j.step ? ` · failed at “${md(j.step, 80)}”` : ""}`,
      );
      const buttons = [
        { label: "View run", url: run.url },
        ...(i.prUrl ? [{ label: `Open PR #${i.pr}`, url: i.prUrl }] : []),
        ...commitButton(run).filter((b) => !b.label.startsWith("Open PR")),
      ];
      const runLine = `run #${run.number ?? "?"}${run.commitKnown === false ? "" : ` · ${code(run.sha.slice(0, 7))}${run.commit ? ` ${md(run.commit, 120)}` : ""}`}`;
      if (intent.role === "author")
        return message({
          accent: colours.failure,
          heading: `🔴 Your PR #${i.pr} broke ${label(i)}`,
          lines: [
            `run #${run.number ?? "?"} · owner: **${i.owner ? md(i.owner) : "unknown"}** (merged it)`,
            ...failed,
          ],
          footer: md(intent.repo.fullName),
          buttons,
        });
      return message({
        accent: colours.failure,
        heading: `🔴 ${label(i)} failed: you own this`,
        lines: [
          runLine,
          ...(from(i) ? [from(i)] : []),
          ...failed,
          "-# Fix it or hand it back. The incident closes itself on the next green run.",
        ],
        footer: md(intent.repo.fullName),
        buttons,
        actions: opts.interactive ? ownershipActions({ ...i, status: "open" }, opts.people ?? []) : [],
      });
    }
    case "incident_handed": {
      const i = intent.incident;
      return message({
        accent: colours.failure,
        heading: `👉 ${md(intent.by)} handed you: ${label(i)}`,
        lines: [
          `${plural(i.failures, "failed run")} since run #${i.firstNumber ?? "?"}`,
          ...(i.pr ? [`from #${i.pr}${i.author ? ` by ${md(i.author)}` : ""}`] : []),
          `-# Fix it or hand it on. It closes itself on the next green run of ${i.kind === "ci" ? code(i.scope) : md(i.scope)}.`,
        ],
        footer: md(intent.repo.fullName),
        buttons: i.prUrl ? [{ label: `Open PR #${i.pr}`, url: i.prUrl }] : [],
        actions: opts.interactive ? ownershipActions({ ...i, status: "open" }, opts.people ?? []) : [],
      });
    }
    case "incident_resolved": {
      const { incident: i, run } = intent;
      const took = i.resolvedAt ? since(i.openedAt, i.resolvedAt) : undefined;
      return message({
        accent: colours.success,
        heading: `✅ Resolved: ${label(i)}`,
        lines: [
          `fixed by run #${run.number ?? "?"} · ${plural(i.failures, "failed run")}${took ? ` · broken for ${took}` : ""}`,
        ],
        footer: md(intent.repo.fullName),
        buttons: [{ label: "View run", url: run.url }],
      });
    }
  }
}

function from(i: IncidentInfo): string {
  if (i.pr)
    return `from #${i.pr}${i.author ? ` by ${md(i.author)}` : ""}${i.merger ? `, merged by ${md(i.merger)}` : ""}`;
  return i.owner ? `pushed by ${md(i.owner)}` : "";
}

function branches(pr: PrSnapshot) {
  return `${code(pr.base)} ← ${code(pr.head)}`;
}

function size(pr: PrSnapshot) {
  if (pr.additions === undefined || pr.deletions === undefined) return "";
  const files = pr.changedFiles === undefined ? "" : ` · ${plural(pr.changedFiles, "file")}`;
  return ` · +${pr.additions} −${pr.deletions}${files}`;
}

export function plural(n: number, word: string) {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

export function since(from: number, to: number): string {
  // Clocks disagree a little (GitHub's timestamps against ours): never show a negative age.
  const minutes = Math.max(0, Math.round((to - from) / 60000));
  if (minutes < 60) return `${minutes}m`;
  const h = Math.floor(minutes / 60);
  return h < 48 ? `${h}h ${minutes % 60}m` : `${Math.floor(h / 24)}d ${h % 24}h`;
}
