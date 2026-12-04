/**
 * Synthetic payloads in GitHub's webhook shape (trimmed to what matters plus some noise). To be replaced or joined by
 * deliveries recorded from the App's "Advanced → Recent deliveries" once it exists (issue #2, step 3).
 */

export const REPO = "Northwind-Co-Software/shipyard";
export const REPO_ID = 1234567890;
export const INSTALLATION_ID = 42;
export const IDS: Record<string, number> = { h1n054ur: 78293294, Arsh1a: 42667460 };

const repository = {
  id: REPO_ID,
  name: "shipyard",
  full_name: REPO,
  private: true,
  owner: { login: "Northwind-Co-Software" },
};
const installation = { id: INSTALLATION_ID };
const person = (login: string) => ({
  login,
  id: IDS[login] ?? 1000 + login.length,
  type: "User",
  html_url: `https://github.com/${login}`,
});

export function pullRequest(overrides: Record<string, unknown> = {}) {
  return {
    url: `https://api.github.com/repos/${REPO}/pulls/12`,
    id: 1234,
    number: 12,
    state: "open",
    title: "Add the billing page",
    body: "Long description that must never reach logs.",
    html_url: `https://github.com/${REPO}/pull/12`,
    draft: false,
    user: person("h1n054ur"),
    base: { ref: "main", sha: "b".repeat(40) },
    head: { ref: "feat/billing", sha: "a".repeat(40) },
    additions: 120,
    deletions: 8,
    changed_files: 5,
    merged: false,
    merged_by: null,
    commits: 3,
    created_at: "2026-09-24T10:00:00Z",
    updated_at: "2026-09-24T10:05:00Z",
    closed_at: null,
    ...overrides,
  };
}

export function pullRequestEvent(action: string, extra: Record<string, unknown> = {}, pr = pullRequest()) {
  return {
    action,
    number: 12,
    pull_request: pr,
    repository,
    installation,
    sender: person("h1n054ur"),
    ...extra,
  };
}

export function reviewEvent(state: string, body: string | null = null, reviewer = "Arsh1a") {
  // The pull request inside a review event is the smaller shape: no additions, deletions or changed_files.
  const { additions, deletions, changed_files, ...pr } = pullRequest();
  return {
    action: "submitted",
    review: {
      id: 9,
      user: person(reviewer),
      body,
      state,
      html_url: `https://github.com/${REPO}/pull/12#pullrequestreview-9`,
      submitted_at: "2026-09-24T11:00:00Z",
    },
    pull_request: pr,
    repository,
    installation,
    sender: person(reviewer),
  };
}

export function workflowRunEvent(overrides: Record<string, unknown> = {}) {
  return {
    action: "completed",
    workflow_run: {
      id: 555,
      run_number: 57,
      run_attempt: 1,
      // As a real Deploy workflow reports it: the run-name is also the run's name, and a deploy started by CI
      // finishing reports the default branch (staging) and its head commit, whatever it deployed.
      name: "Deploy to production · Merge pull request #43 from Northwind-Co-Software/staging",
      display_title: "Deploy to production · Merge pull request #43 from Northwind-Co-Software/staging",
      path: ".github/workflows/deploy.yml",
      event: "workflow_run",
      status: "completed",
      conclusion: "success",
      head_branch: "staging",
      head_sha: "abcdef1234567890abcdef1234567890abcdef12",
      head_commit: { id: "abcdef1", message: "Add the billing page\n\nLonger body." },
      html_url: `https://github.com/${REPO}/actions/runs/555`,
      run_started_at: "2026-09-24T10:00:00Z",
      updated_at: "2026-09-24T10:03:12Z",
      actor: person("h1n054ur"),
      triggering_actor: person("Arsh1a"),
      ...overrides,
    },
    workflow: { id: 7, name: "Deploy" },
    repository,
    installation,
    sender: person("h1n054ur"),
  };
}

export function ciRunEvent(overrides: Record<string, unknown> = {}) {
  return workflowRunEvent({
    name: "CI",
    display_title: "Add the billing page",
    path: ".github/workflows/ci.yml",
    event: "push",
    head_branch: "main",
    conclusion: "failure",
    ...overrides,
  });
}

export function withRepository(payload: object, fullName: string, id = 999) {
  return { ...payload, repository: { ...repository, id, full_name: fullName } };
}

/** The settings the fixture repository is tracked with in D1. */
export const SETTINGS = {
  repoId: REPO_ID,
  fullName: REPO,
  ciPath: ".github/workflows/ci.yml",
  deployPath: ".github/workflows/deploy.yml",
  sites: { production: "https://shipyard-web.fly.dev", staging: "https://shipyard-web-staging.fly.dev" },
  branches: { main: "production", staging: "staging" },
};

export function workflowJobEvent(overrides: Record<string, unknown> = {}, action = "completed") {
  return {
    action,
    workflow_job: {
      id: 9001,
      run_id: 555,
      run_attempt: 1,
      workflow_name: "Deploy to production · Merge pull request #43 from Northwind-Co-Software/staging",
      name: "Migrate the database",
      status: "completed",
      conclusion: "success",
      started_at: "2026-09-24T10:00:10Z",
      completed_at: "2026-09-24T10:00:58Z",
      html_url: `https://github.com/${REPO}/actions/runs/555/job/9001`,
      steps: [
        { name: "Set up job", status: "completed", conclusion: "success", number: 1 },
        { name: "Run migrations", status: "completed", conclusion: "success", number: 2 },
      ],
      ...overrides,
    },
    repository,
    installation,
    sender: person("h1n054ur"),
  };
}
