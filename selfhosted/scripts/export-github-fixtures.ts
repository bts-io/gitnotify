// Run from cloud/: bun ../selfhosted/scripts/export-github-fixtures.ts
import * as f from "../../cloud/tests/fixtures/github";

const fixtures = [
  { name: "pull_request", payload: f.pullRequestEvent("opened") },
  { name: "pull_request_review", payload: f.reviewEvent("approved") },
  { name: "workflow_run", payload: f.workflowRunEvent() },
  { name: "workflow_run", payload: f.ciRunEvent() },
  { name: "workflow_job", payload: f.workflowJobEvent() },
  { name: "pull_request", payload: f.withRepository(f.pullRequestEvent("opened"), "someone/else", 7) },
];
await Bun.write(new URL("../tests/fixtures/github.json", import.meta.url), JSON.stringify(fixtures, null, 2) + "\n");

// Keep the TypeScript schemas as the oracle for field presence and validation.
import {
  repositoryEvent, pullRequestEvent, pullRequestReviewEvent,
  workflowRunEvent, workflowJobEvent,
} from "../../cloud/src/core/github/events";
const schemas = { pull_request: pullRequestEvent, pull_request_review: pullRequestReviewEvent,
  workflow_run: workflowRunEvent, workflow_job: workflowJobEvent };
const cases: object[] = [];
for (const fixture of fixtures) {
  const schema = schemas[fixture.name as keyof typeof schemas];
  const add = (label: string, payload: unknown) => {
    const result = schema.safeParse(payload);
    const repo = repositoryEvent.safeParse(payload);
    cases.push({ label, name: fixture.name, payload,
      expected: result.success && repo.success ? { repository: repo.data, event: result.data } : null });
  };
  add("original", fixture.payload);
  const walk = (obj: object, path: string[] = []) => {
    for (const [key, value] of Object.entries(obj)) {
      const location = [...path, key];
      for (const replacement of [undefined, null, 42, "wrong", false, [], {}, ...(value && typeof value === "object" ? [Object.values(value)] : []), ...(key === "html_url" ? ["  https://example.com/x  ", "https://exa\nmple.com", "mailto:a@example.com", "relative/path", "https:/example.com"] : [])]) {
        const copy = structuredClone(fixture.payload);
        let parent: any = copy;
        for (const part of path) parent = parent[part];
        if (replacement === undefined) delete parent[key];
        else parent[key] = replacement;
        add(location.join(".") + ":" + JSON.stringify(replacement), copy);
      }
      if (value && typeof value === "object" && !Array.isArray(value)) walk(value, location);
    }
  };
  walk(fixture.payload);
}
await Bun.write(new URL("../tests/fixtures/github-parse-cases.json", import.meta.url),
  JSON.stringify(cases) + "\n");
