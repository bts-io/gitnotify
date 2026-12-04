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
import { callbackFits, card, code, html, type TelegramCard, type TelegramMessage, when } from "./cards";

export { clipLines, MAX_TEXT } from "./cards";

/**
 * Telegram's rendering of GitNotify core state: the live PR and run cards. Pure. All text
 * from GitHub is escaped here, at the edge; core holds raw values.
 */

export type TelegramRenderOptions = {
  /** Ownership buttons. Off until T4 answers their callback queries. */
  interactive?: boolean;
  /** GitHub logins linked in this group: who an incident can be handed to. */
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

export function renderTelegramPr(s: PrState): TelegramMessage {
  const { pr } = s;
  const phase = prPhase(s);
  const names = (list: string[]) => list.map((l) => html(l)).join(", ");
  const look: { emoji: string; status: string } =
    phase.phase === "merged"
      ? {
          emoji: "🟣",
          status: `merged into ${code(pr.base)}${phase.by ? ` by ${html(phase.by)}` : ""}`,
        }
      : phase.phase === "closed"
        ? { emoji: "⚫", status: "closed" }
        : phase.phase === "draft"
          ? { emoji: "⚪", status: "draft" }
          : phase.phase === "changes_requested"
            ? { emoji: "🔴", status: `changes requested by ${names(phase.by)}` }
            : phase.phase === "waiting"
              ? {
                  emoji: "🟡",
                  status: `waiting for review → ${[...phase.reviewers.map((r) => html(r)), ...phase.teams.map((t) => `team ${html(t)}`)].join(", ")}`,
                }
              : phase.phase === "approved"
                ? { emoji: "✅", status: `approved by ${names(phase.by)}` }
                : { emoji: "⚪", status: "open" };
  const size =
    pr.additions !== undefined && pr.deletions !== undefined
      ? ` · +${pr.additions} −${pr.deletions}${pr.changedFiles !== undefined ? ` · ${plural(pr.changedFiles, "file")}` : ""}${pr.commits !== undefined ? ` · ${plural(pr.commits, "commit")}` : ""}`
      : "";
  const reviewers = [
    ...Object.entries(s.reviewers).map(([login, r]) => `${REVIEWER_EMOJI[r.state]} ${html(login)}`),
    ...s.teams.map((t) => `🟡 team ${html(t)}`),
  ];
  const timeline = [
    ...(s.earlier > 0 ? [`<i>… ${s.earlier} earlier · full history on GitHub</i>`] : []),
    ...s.timeline.map((e) => `${when(e.at)} ${telegramEventText(e.event)}`),
  ];
  const open = pr.status !== "merged" && pr.status !== "closed";
  return card({
    heading: `${look.emoji} #${pr.number} ${html(pr.title, 150)}`,
    lines: [
      `<b>${look.status}</b>`,
      `${html(pr.author)} · ${code(pr.base)} ← ${code(pr.head)}${size}`,
      ...(reviewers.length ? [`Reviewers: ${reviewers.join(" · ")}`] : []),
    ],
    sections: timeline.length ? [timeline.join("\n")] : [],
    footer: html(pr.repo),
    buttons: [
      ...(open ? [{ label: "Review changes", url: `${pr.url}/files` }] : []),
      { label: "Open PR", url: pr.url },
    ],
  });
}

/** One timeline line. */
export function telegramEventText(e: PrEvent): string {
  switch (e.type) {
    case "opened":
      return e.draft ? `opened as a draft by ${html(e.actor)}` : `opened by ${html(e.actor)}`;
    case "ready":
      return `marked ready for review by ${html(e.actor)}`;
    case "draft":
      return `converted to draft by ${html(e.actor)}`;
    case "reopened":
      return `reopened by ${html(e.actor)}`;
    case "pushed": {
      const total = e.commits !== undefined ? ` · ${plural(e.commits, "commit")} in total` : "";
      return `${html(e.actor)} pushed ${e.sha ? code(e.sha.slice(0, 7)) : "new commits"}${total}`;
    }
    case "closed":
      return `closed by ${html(e.actor)}`;
    case "merged":
      return `🟣 merged into ${code(e.base)}${e.by ? ` by ${html(e.by)}` : ""}`;
    case "title":
      return `title changed by ${html(e.actor)}`;
    case "review_requested":
      return e.team
        ? `review requested → team ${html(e.team)}`
        : `review requested → <b>${html(e.reviewer ?? "?")}</b>`;
    case "review_request_removed":
      return e.team
        ? `review request removed: team ${html(e.team)}`
        : `review request removed: ${html(e.reviewer ?? "?")}`;
    case "approved":
      return `✅ approved by <b>${html(e.reviewer)}</b>`;
    case "changes_requested":
      return `🔴 changes requested by <b>${html(e.reviewer)}</b>${e.said ? `: “${html(e.said, 140)}”` : ""}`;
    case "commented":
      return e.said
        ? `💬 ${html(e.reviewer)}: “${html(e.said, 140)}”`
        : `💬 ${html(e.reviewer)} left review comments`;
    case "dismissed":
      return `review by ${html(e.reviewer)} dismissed`;
    case "incident_opened":
      return `🔴 broke ${label(e)}${e.run ? ` (run #${e.run})` : ""} · owner ${e.owner ? html(e.owner) : "unknown"}`;
    case "incident_fixed":
      return `✅ fixed ${label(e)}${e.run ? ` (run #${e.run})` : ""}`;
    case "incident_owner":
      return e.by === e.to
        ? `🔧 ${html(e.by)} took ${label(e)}`
        : `👉 ${html(e.by)} handed ${label(e)} to ${html(e.to)}`;
  }
}

/** "CI on `main`" / "Deploy to production": how an incident's workflow and scope read. */
export function label(i: { kind: "ci" | "deploy"; scope: string; label?: string | undefined }): string {
  return i.kind === "ci" ? `CI on ${code(i.scope)}` : html(i.label ?? `deploy to ${i.scope}`, 120);
}

// ── Run card ───────────────────────────────────────────────────────────────────────────────────────────────

function runLook(run: RunSnapshot): { emoji: string; status: string } {
  if (run.status !== "completed") return { emoji: "🟡", status: "running" };
  const c = run.conclusion ?? "";
  if (c === "success") return { emoji: "🟢", status: "success" };
  if (FAILED.has(c)) return { emoji: "🔴", status: c.replace(/_/g, " ") };
  return { emoji: "⚪", status: html(c.replace(/_/g, " ") || "finished") };
}

function jobLine(j: JobSnapshot): string {
  const name = `<b>${html(j.name, 80)}</b>`;
  if (j.status === "completed") {
    const c = j.conclusion ?? "";
    const took = duration(j.startedAt, j.completedAt);
    if (c === "success") return `✅ ${name}${took ? ` · ${took}` : ""}`;
    if (c === "skipped") return `⏭️ ${name} · skipped`;
    if (FAILED.has(c))
      return `❌ ${name}${took ? ` · ${took}` : ""}${j.failedStep ? ` · failed at “${html(j.failedStep, 80)}”` : ""}`;
    return `⏹️ ${name} · ${html(c.replace(/_/g, " ") || "finished")}`;
  }
  if (j.status === "in_progress")
    return `⏳ ${name} · running${j.startedAt ? ` since ${when(j.startedAt)}` : ""}`;
  return `⏸️ ${name} · ${html(j.status.replace(/_/g, " "))}`;
}

/** "I'll take it" plus "Hand to X" for everyone else linked in this group; the author's button says "Hand back". */
export function telegramOwnershipButtons(
  i: { id?: number; status: string; owner?: string; author?: string },
  people: string[],
): NonNullable<TelegramCard["actions"]> {
  if (!i.id || i.status !== "open") return [];
  const owner = (i.owner ?? "").toLowerCase();
  return [
    { label: "🔧 I'll take it", data: `own:take:${i.id}` },
    ...people
      .filter((p) => p.toLowerCase() !== owner)
      .slice(0, 4)
      .map((p) => ({
        label: `${p.toLowerCase() === (i.author ?? "").toLowerCase() ? "↩️ Hand back to" : "👉 Hand to"} ${p}`,
        data: `own:give:${p}:${i.id}`,
      })),
  ].filter((a) => callbackFits(a.data));
}

export function renderTelegramRun(
  s: RunState,
  opts: TelegramRenderOptions = {},
): TelegramMessage | undefined {
  if (!runVisible(s) || !s.run) return undefined;
  const run = s.run;
  const look = runLook(run);
  const jobs = Object.values(s.jobs).sort(
    (a, b) => (a.startedAt ?? a.seen) - (b.startedAt ?? b.seen) || a.name.localeCompare(b.name),
  );
  const shown = jobs.slice(0, MAX_JOBS);
  const jobLines = shown.map(jobLine);
  if (jobs.length > shown.length) jobLines.push(`<i>… ${jobs.length - shown.length} more jobs on GitHub</i>`);
  const meta = [
    `<b>${look.status}</b>`,
    ...(run.number !== undefined
      ? [`run #${run.number}${s.attempt > 1 ? ` · attempt ${s.attempt}` : ""}`]
      : []),
    ...(run.actor ? [`by ${html(run.actor)}`] : []),
    ...(run.startedAt ? [`started ${when(run.startedAt)}`] : []),
    ...(run.status === "completed" && duration(run.startedAt, run.updatedAt)
      ? [`took ${duration(run.startedAt, run.updatedAt)}`]
      : []),
  ].join(" · ");
  const ok = run.status === "completed" && run.conclusion === "success";
  return card({
    heading:
      run.kind === "ci"
        ? `${look.emoji} CI on ${code(run.branch ?? "?")}`
        : `${look.emoji} ${html(run.title, 150)}`,
    lines: [
      ...(run.kind === "ci" ? [`<b>${html(run.title, 150)}</b>`] : []),
      meta,
      ...(s.incident ? [incidentLine(s.incident, run)] : []),
      commitLine(run),
    ].filter((l) => l !== ""),
    sections: jobLines.length ? [jobLines.join("\n")] : [],
    footer: html(run.repo),
    buttons: [
      { label: "View run", url: run.url },
      ...commitButton(run),
      ...(ok && run.kind === "deploy" && run.site ? [{ label: "Open site", url: run.site }] : []),
    ],
    actions: opts.interactive && s.incident ? telegramOwnershipButtons(s.incident, opts.people ?? []) : [],
  });
}

/** The commit a run built, or, for a deploy started by CI (reported on the default branch), its PR. */
function commitLine(run: RunSnapshot): string {
  if (run.commitKnown === false) return run.pr ? `from #${run.pr}` : "";
  const branch = run.branch && run.kind !== "ci" ? ` · ${code(run.branch)}` : "";
  return `${code(run.sha.slice(0, 7))}${run.commit ? ` ${html(run.commit, 120)}` : ""}${branch}`;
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
    ? ` · from #${i.pr}${i.author ? ` by ${html(i.author)}` : ""}${i.merger && i.merger !== i.author ? `, merged by ${html(i.merger)}` : ""}`
    : "";
  if (i.status === "resolved") {
    if (run.conclusion === "success")
      return `✅ <b>fixes</b> the failure since run #${i.firstFailure ?? "?"}${i.owner ? ` · owner was ${html(i.owner)}` : ""}`;
    return `✅ <b>fixed</b> by run #${i.resolvedBy ?? "?"}${i.owner ? ` · owner ${html(i.owner)}` : ""}${from}`;
  }
  const still = i.failures > 1 ? ` · still failing (${i.failures} failed runs)` : "";
  return `🔧 <b>owner: ${i.owner ? html(i.owner) : "unknown"}</b>${from}${still}`;
}

export function plural(n: number, word: string): string {
  if (word === "person") return `${n} ${n === 1 ? "person" : "people"}`;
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
