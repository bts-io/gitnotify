import { describe, expect, it } from "vitest";
import {
  applyPrFact,
  type PrFact,
  type PrSnapshot,
  type PrState,
  prPhase,
  TIMELINE,
} from "../../src/core/pr";
import {
  applyRunFact,
  type JobSnapshot,
  type RunFact,
  type RunSnapshot,
  type RunState,
  runVisible,
} from "../../src/core/run";
import type { Intent } from "../../src/core/types";
import {
  type DiscordMessage,
  IS_COMPONENTS_V2,
  MAX_TEXT,
  message,
  textLength,
} from "../../src/discord/message";
import { eventText, ownershipActions, renderIntent, renderPr, renderRun } from "../../src/discord/render";

const REPO = "Northwind-Co-Software/shipyard";
const T = Date.parse("2026-09-24T10:00:00Z");

function inspect(msg: DiscordMessage | undefined) {
  expect(msg).toBeDefined();
  const body = msg as unknown as Record<string, unknown>;
  expect(body.flags).toBe(IS_COMPONENTS_V2);
  expect(body.allowed_mentions).toEqual({ parse: [] });
  expect(body).not.toHaveProperty("content");
  expect(body).not.toHaveProperty("embeds");
  expect(textLength(msg!)).toBeLessThanOrEqual(MAX_TEXT);
  const container = msg!.components[0];
  const text = container.components.flatMap((c) => (c.type === 10 ? [c.content] : [])).join("\n");
  const buttons = container.components.flatMap((c) => (c.type === 1 ? c.components.map((b) => b.label) : []));
  return { accent: container.accent_color, text, buttons };
}

const pr: PrSnapshot = {
  repo: REPO,
  repoId: 1,
  number: 42,
  title: "Bring staging up to main",
  url: `https://github.com/${REPO}/pull/42`,
  author: "h1n054ur",
  base: "staging",
  head: "feature/x",
  draft: false,
  status: "open",
  additions: 120,
  deletions: 30,
  changedFiles: 4,
  commits: 3,
};
let n = 0;
const fact = (over: Partial<PrFact> = {}): PrFact => ({
  kind: "pr",
  id: `d${++n}`,
  at: T + n * 1000,
  pr,
  ...over,
});
const fold = (...facts: PrFact[]) =>
  facts.reduce<PrState | undefined>((s, f) => applyPrFact(s, f), undefined)!;

describe("core PR state", () => {
  it("stores structured events in order, never text", () => {
    const s = fold(
      fact({ event: { type: "opened", actor: "h1n054ur", draft: false } }),
      fact({ event: { type: "title", actor: "x" } }),
    );
    expect(s.timeline.map((e) => e.event.type)).toEqual(["opened", "title"]);
  });

  it("applying the same delivery twice changes nothing; older events never overwrite newer state", () => {
    const f = fact({ event: { type: "reopened", actor: "a" } });
    expect(applyPrFact(fold(f), f)).toEqual(fold(f));
    const newer = fact({ pr: { ...pr, title: "New" }, reviewer: { login: "Arsh1a", state: "approved" } });
    const older = {
      ...fact({ pr: { ...pr, title: "Old" }, reviewer: { login: "Arsh1a", state: "requested" } }),
      at: T - 1,
    };
    const s = fold(newer, older);
    expect(s.pr.title).toBe("New");
    expect(s.reviewers.Arsh1a?.state).toBe("approved");
  });

  it("phases: draft → waiting → changes → approved → merged", () => {
    let s = fold(fact({ pr: { ...pr, draft: true } }));
    expect(prPhase(s)).toEqual({ phase: "draft" });
    s = applyPrFact(
      s,
      fact({ pr: { ...pr, draft: false }, reviewer: { login: "Arsh1a", state: "requested" } }),
    );
    expect(prPhase(s)).toEqual({ phase: "waiting", reviewers: ["Arsh1a"], teams: [] });
    s = applyPrFact(s, fact({ reviewer: { login: "Arsh1a", state: "changes_requested" } }));
    expect(prPhase(s).phase).toBe("changes_requested");
    s = applyPrFact(s, fact({ reviewer: { login: "Arsh1a", state: "approved" } }));
    expect(prPhase(s)).toEqual({ phase: "approved", by: ["Arsh1a"] });
    s = applyPrFact(s, fact({ pr: { ...pr, status: "merged", mergedBy: "Arsh1a" } }));
    expect(prPhase(s)).toEqual({ phase: "merged", by: "Arsh1a" });
  });

  it("keeps the latest timeline events and counts the rest", () => {
    const s = fold(
      ...Array.from({ length: TIMELINE + 4 }, () => fact({ event: { type: "title", actor: "x" } })),
    );
    expect(s.timeline).toHaveLength(TIMELINE);
    expect(s.earlier).toBe(4);
  });
});

describe("Discord PR card", () => {
  it("renders phase, sizes, reviewers and the timeline as text", () => {
    const s = fold(
      fact({ event: { type: "opened", actor: "h1n054ur", draft: false } }),
      fact({
        event: { type: "review_requested", reviewer: "Arsh1a" },
        reviewer: { login: "Arsh1a", state: "requested" },
      }),
    );
    const c = inspect(renderPr(s));
    expect(c.accent).toBe(0xf59e0b);
    expect(c.text).toContain("### 🟡 #42 Bring staging up to main");
    expect(c.text).toContain("**waiting for review → Arsh1a**");
    expect(c.text).toContain("h1n054ur · `staging` ← `feature/x` · +120 −30 · 4 files · 3 commits");
    expect(c.text).toContain("Reviewers: 🟡 Arsh1a");
    expect(c.text).toContain("opened by h1n054ur");
    expect(c.text).toContain("review requested → **Arsh1a**");
    expect(c.buttons).toEqual(["Review changes", "Open PR"]);
  });

  it("escapes GitHub text at render time", () => {
    const s = fold(
      fact({
        pr: { ...pr, title: "@everyone [x](https://evil) <@1>" },
        event: { type: "commented", reviewer: "a", said: "**hi** <@2>" },
      }),
    );
    const c = inspect(renderPr(s));
    expect(c.text).toContain("\\@everyone \\[x\\]\\(https\\://evil\\) \\<\\@1\\>");
    expect(c.text).toContain("“\\*\\*hi\\*\\* \\<\\@2\\>”");
  });

  it("merged: violet, only Open PR", () => {
    const c = inspect(renderPr(fold(fact({ pr: { ...pr, status: "merged", mergedBy: "Arsh1a" } }))));
    expect(c.accent).toBe(0x8b5cf6);
    expect(c.text).toContain("**merged into `staging` by Arsh1a**");
    expect(c.buttons).toEqual(["Open PR"]);
  });

  it.each([
    [
      { type: "pushed", actor: "a", sha: "abcdef1234", commits: 3 },
      "a pushed `abcdef1` · 3 commits in total",
    ],
    [{ type: "merged", base: "main", by: "b" }, "🟣 merged into `main` by b"],
    [
      { type: "changes_requested", reviewer: "r", said: "split it" },
      "🔴 changes requested by **r**: “split it”",
    ],
    [
      { type: "incident_opened", kind: "ci", scope: "main", run: 90, owner: "o" },
      "🔴 broke CI on `main` (run #90) · owner o",
    ],
    [
      { type: "incident_fixed", kind: "deploy", scope: "production", label: "Deploy to production", run: 92 },
      "✅ fixed Deploy to production (run #92)",
    ],
    [
      { type: "incident_owner", kind: "ci", scope: "main", by: "a", to: "b" },
      "👉 a handed CI on `main` to b",
    ],
  ] as const)("timeline text for %o", (event, text) => {
    expect(eventText(event as never)).toBe(text);
  });
});

const run: RunSnapshot = {
  repo: REPO,
  repoId: 1,
  kind: "deploy",
  ignored: false,
  title: "Deploy to production · Give the migration machine the CA",
  number: 57,
  status: "in_progress",
  branch: "main",
  sha: "6d7392a000000000000000000000000000000000",
  commit: "Give the migration machine the CA",
  url: `https://github.com/${REPO}/actions/runs/555`,
  actor: "Arsh1a",
  startedAt: T,
  updatedAt: T + 1000,
  site: "https://shipyard-web.fly.dev",
};
let m = 0;
const rf = (over: Partial<RunFact>): RunFact => ({ kind: "run", id: `r${++m}`, at: T + m, ...over });
const job = (id: number, name: string, over: Partial<JobSnapshot> = {}): JobSnapshot => ({
  id,
  name,
  status: "completed",
  conclusion: "success",
  startedAt: T + id * 1000,
  completedAt: T + id * 1000 + 48_000,
  ...over,
});
const foldRun = (...facts: RunFact[]) =>
  facts.reduce<RunState | undefined>((s, f) => applyRunFact(s, f, { runId: 555, attempt: 1 }), undefined)!;

describe("core run state + Discord run card", () => {
  it("running: every job with its state", () => {
    const s = foldRun(
      rf({ run }),
      rf({ job: job(1, "What changed") }),
      rf({
        job: job(2, "Deploy the web app", {
          status: "in_progress",
          conclusion: undefined,
          completedAt: undefined,
        }),
      }),
      rf({
        job: job(3, "Deploy the worker", {
          status: "queued",
          conclusion: undefined,
          startedAt: undefined,
          completedAt: undefined,
        }),
      }),
    );
    const c = inspect(renderRun(s));
    expect(c.accent).toBe(0xf59e0b);
    expect(c.text).toContain("✅ **What changed** · 48s");
    expect(c.text).toContain("⏳ **Deploy the web app** · running since <t:");
    expect(c.text).toContain("⏸️ **Deploy the worker** · queued");
    expect(c.buttons).toEqual(["View run", "Commit"]);
  });

  it("success: Open site; failure: the failing step; a CI-started deploy: its PR instead of a commit", () => {
    expect(
      inspect(renderRun(foldRun(rf({ run: { ...run, status: "completed", conclusion: "success" } }))))
        .buttons,
    ).toEqual(["View run", "Commit", "Open site"]);
    const failed = inspect(
      renderRun(
        foldRun(
          rf({ run: { ...run, status: "completed", conclusion: "failure" } }),
          rf({ job: job(1, "Deploy", { conclusion: "failure", failedStep: "wrangler deploy" }) }),
        ),
      ),
    );
    expect(failed.text).toContain("❌ **Deploy** · 48s · failed at “wrangler deploy”");
    const viaCi = inspect(
      renderRun(
        foldRun(
          rf({ run: { ...run, commitKnown: false, pr: 43, branch: undefined, commit: undefined } }),
          rf({ job: job(1, "Deploy", { status: "in_progress" }) }),
        ),
      ),
    );
    expect(viaCi.text).toContain("from #43");
    expect(viaCi.buttons).toEqual(["View run", "Open PR #43"]);
  });

  it("hidden until something runs; skipped deploys and PR CI never show", () => {
    expect(runVisible(foldRun(rf({ run: { ...run, status: "queued" } })))).toBe(false);
    // GitHub says "in progress" before it skips every job (a deploy after a PR's CI): nothing shows until a job runs.
    expect(runVisible(foldRun(rf({ run })))).toBe(false);
    expect(
      runVisible(
        foldRun(rf({ run }), rf({ job: job(1, "D", { status: "completed", conclusion: "skipped" }) })),
      ),
    ).toBe(false);
    expect(runVisible(foldRun(rf({ run }), rf({ job: job(1, "D", { status: "in_progress" }) })))).toBe(true);
    expect(
      renderRun(foldRun(rf({ run: { ...run, status: "completed", conclusion: "skipped" } }))),
    ).toBeUndefined();
    expect(
      renderRun(foldRun(rf({ run: { ...run, kind: "ci", ignored: true } }), rf({ job: job(1, "x") }))),
    ).toBeUndefined();
  });

  it("never moves a job or the run backwards", () => {
    const s = foldRun(
      rf({ run: { ...run, status: "completed", conclusion: "success" } }),
      rf({ job: job(1, "D") }),
      rf({ job: job(1, "D", { status: "in_progress" }) }),
      rf({ run }),
    );
    expect(s.jobs["1"]?.status).toBe("completed");
    expect(s.run?.status).toBe("completed");
  });

  it("ownership buttons for an open incident, only when interactive; ids, not names, in custom ids", () => {
    const s = foldRun(
      rf({
        run: { ...run, kind: "ci", status: "completed", conclusion: "failure" },
        incident: { id: 7, status: "open", owner: "Arsh1a", author: "h1n054ur", failures: 1 },
      }),
    );
    const labels = (interactive: boolean) =>
      renderRun(s, { interactive, people: ["h1n054ur", "Arsh1a"] })!.components[0].components.flatMap((c) =>
        c.type === 1 ? c.components.map((b) => b.label) : [],
      );
    expect(labels(true)).toEqual(["🔧 I'll take it", "↩️ Hand back to h1n054ur", "View run", "Commit"]);
    expect(labels(false)).toEqual(["View run", "Commit"]);
    expect(ownershipActions({ id: 7, status: "open", owner: "Arsh1a" }, ["h1n054ur"])).toEqual([
      { label: "🔧 I'll take it", customId: "own:take:7", primary: true },
      { label: "👉 Hand to h1n054ur", customId: "own:give:h1n054ur:7" },
    ]);
    expect(ownershipActions({ id: 7, status: "resolved" }, ["x"])).toEqual([]);
  });

  it("many jobs stay inside Discord's limits", () => {
    const s = foldRun(
      rf({ run }),
      ...Array.from({ length: 60 }, (_, i) => rf({ job: job(i + 1, `Web tests · part ${i + 1} of 60`) })),
    );
    expect(inspect(renderRun(s)).text).toContain("more jobs on GitHub");
  });
});

describe("Discord DMs for intents", () => {
  const repo = { id: 1, fullName: REPO };
  const incident = {
    id: 7,
    kind: "ci" as const,
    scope: "main",
    owner: "Arsh1a",
    merger: "Arsh1a",
    author: "h1n054ur",
    pr: 42,
    prUrl: pr.url,
    failures: 1,
    firstNumber: 90,
    openedAt: T,
  };
  const cases: [Intent, string][] = [
    [{ kind: "review_requested", key: "k", to: { login: "Arsh1a" }, repo, pr }, "🟡 Review requested: #42"],
    [
      {
        kind: "review_result",
        key: "k",
        to: { login: "h1n054ur" },
        repo,
        pr,
        state: "approved",
        reviewer: "Arsh1a",
        reviewUrl: pr.url,
      },
      "✅ Approved: #42",
    ],
    [
      {
        kind: "review_result",
        key: "k",
        to: { login: "h1n054ur" },
        repo,
        pr,
        state: "changes_requested",
        reviewer: "Arsh1a",
        said: "split",
        reviewUrl: pr.url,
      },
      "🔴 Changes requested: #42",
    ],
    [
      {
        kind: "incident_opened",
        key: "k",
        to: { login: "Arsh1a" },
        repo,
        role: "owner",
        incident,
        run: { ...run, kind: "ci" },
        failedJobs: [{ name: "Worker tests", step: "bun test" }],
      },
      "you own this",
    ],
    [
      {
        kind: "incident_opened",
        key: "k",
        to: { login: "h1n054ur" },
        repo,
        role: "author",
        incident,
        run: { ...run, kind: "ci" },
        failedJobs: [],
      },
      "Your PR #42 broke CI on",
    ],
    [
      { kind: "incident_handed", key: "k", to: { login: "h1n054ur" }, repo, by: "Arsh1a", incident },
      "Arsh1a handed you",
    ],
    [
      {
        kind: "incident_resolved",
        key: "k",
        to: { login: "Arsh1a" },
        repo,
        incident: { ...incident, resolvedAt: T + 3_600_000 },
        run,
      },
      "✅ Resolved: CI on",
    ],
  ];
  it.each(cases)("%o", (intent, heading) => {
    expect(
      inspect(renderIntent(intent, { interactive: true, people: ["h1n054ur", "Arsh1a"] })).text,
    ).toContain(heading);
  });

  it("the owner's DM carries the ownership buttons when interactive", () => {
    const body = renderIntent(cases[3]![0], { interactive: true, people: ["h1n054ur", "Arsh1a"] });
    expect(JSON.stringify(body)).toContain("own:take:7");
  });
});

describe("message builder", () => {
  it("puts interactive buttons in a row above the links", () => {
    const msg = message({
      accent: 0,
      heading: "h",
      lines: [],
      buttons: [{ label: "L", url: "https://x.y" }],
      actions: [{ label: "A", customId: "own:take:1", primary: true }],
    });
    const rows = msg.components[0].components.filter((c) => c.type === 1);
    expect(rows.map((r) => r.components.map((b) => ("custom_id" in b ? b.custom_id : b.label)))).toEqual([
      ["own:take:1"],
      ["L"],
    ]);
  });
});
