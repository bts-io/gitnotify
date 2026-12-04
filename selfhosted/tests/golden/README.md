# Golden cases

Language-neutral fixtures that every GitNotify implementation must reproduce exactly: the Cloudflare Worker in `cloud/` (the reference) and the self-hosted server in `selfhosted/`. Each case is one JSON file holding an input and the exact output the Worker produces for it.

The same files live in `cloud/tests/golden/` and `selfhosted/tests/golden/`. Each split repository stays self-contained, so the copy is deliberate. Never edit a case by hand. After an intended change to the Worker, regenerate both folders from `cloud/`:

```sh
bun run golden:export
```

`cloud/tests/unit/golden.test.ts` fails when the Worker no longer reproduces a case, when a file differs from what the export writes, or when the two folders differ by a single byte.

## Files

- Folders by area: `core/` (GitHub events to state, incidents, digests), `discord/`, `slack/`, `telegram/` (rendering).
- One case per file, `<area>/<case>.json`. The file path without `.json` equals the case's `name`.
- Encoding: UTF-8 with non-ASCII characters written as they are (emoji, `…` U+2026, `←` U+2190, `−` U+2212, the word joiner U+2060). Two-space indentation and a final newline, exactly what JavaScript's `JSON.stringify(case, null, 2) + "\n"` writes.

Every file is one object with these members, in this order:

| Member | Type | Meaning |
|---|---|---|
| `name` | string | `<area>/<case>`, unique |
| `kind` | string | Which function is under test, see *Kinds* |
| `description` | string | What the case shows, for people |
| `input` | object | The arguments, see each kind |
| `output` | any JSON | What the Worker returned |

## Conventions

**Absent is not null.** An optional field that has no value is left out of the object entirely, both in inputs and outputs. `null` appears only where the Worker really returns or stores it: SQL `NULL` columns in incident and merge rows, payload fields GitHub sends as `null`, and a `render.run` output for a run that is not shown.

**Comparing.** Parse the file and your result as JSON and compare them structurally. Arrays are ordered and their order matters. Object member order does not matter, with one exception: in PR state, `reviewers` is an ordered map. A reviewer is appended when first seen, keeps its place when updated, and goes to the end if removed and added again. Phases and cards list reviewers in that order. (The Worker's own test is stricter and compares serialised text.)

**Numbers.** Every time is an integer count of milliseconds since the Unix epoch, UTC. ISO 8601 times in payloads (`2026-09-24T10:00:00Z`) are parsed to that. Discord's `<t:N:R>`, Slack's `<!date^N^…>` and Telegram's `<tg-time unix="N">` carry whole seconds, which is the millisecond time divided by 1000 and rounded down.

**Lengths.** Every clip limit (`max` arguments, title 150, job name 80, review line 300, Discord's 1,200 character heading, Slack's 3,000 character section, Telegram's 4,096 character message) counts UTF-16 code units, the length JavaScript reports, not bytes and not grapheme clusters. Most emoji count as 2. A clipped text keeps `max - 1` units and appends `…`. Telegram's callback data limit is the one exception: 64 bytes of UTF-8.

**Fixed clock.** Every case runs with the wall clock fixed at `1790251200000` (2026-09-24T12:00:00Z), called `NOW` below. Inputs carry their own times where the code takes one (`now` in `core.route` and `core.incident`). Code that reads the wall clock directly (the `at` of follow-up facts from incidents and ownership changes) sees `NOW`.

**Fixed ids.** Delivery ids, interaction ids, run keys and incident ids are written into the inputs. No case depends on a random value. New incident rows take SQLite's `AUTOINCREMENT` id in a fresh database: 1 when the table starts empty, else one more than the highest id given.

**Time zones.** Digest headings show the slot in the case's `tz` as an English (en-GB) weekday name and a 24 hour `HH:MM` time, for example `Thursday 22:00`. The cases use `Australia/Sydney`. Nothing else depends on the host's time zone.

## Kinds

Type names below refer to files in the GitNotify monorepo: `cloud/src/core/types.ts`, `pr.ts`, `run.ts`, `incidents.ts` and `digest.ts`, which define every field. A short summary of each is given where a case needs it.

### `core.route`

GitHub webhook in, what it changes out (`route()` in `cloud/src/core/route.ts` in the GitNotify monorepo).

Input:

| Field | Type | Meaning |
|---|---|---|
| `settings` | `RepoSettings` or null | The tracked repository's settings. null means not tracked |
| `event` | string | The `X-GitHub-Event` header |
| `delivery` | string | The `X-GitHub-Delivery` id. Fact ids and intent keys derive from it |
| `payload` | object | The webhook body, already signature checked. Unknown fields are ignored |
| `now` | integer | Used when the event carries no time of its own |

Output, a `Routed`, one of:

- `{ "kind": "work", "repo", "facts", "intents" }`. `repo` is `{ id, fullName, installationId? }`. `facts` is a list of `{ entity, repoId, fact }`, plus `runId` and `attempt` for run facts. `entity` is `pr:<repo id>:<number>` or `run:<repo id>:<run id>:<attempt>`. `intents` lists who to notify (`review_requested` or `review_result`).
- `{ "kind": "ignored", "repo"?, "reason" }` with `reason` one of `untracked-repository`, `unhandled` (a known event GitNotify does not show) or `unparsed` (the payload does not match the schema). `repo` is present when the payload names one.

Covered: every `pull_request` action core handles plus a few it ignores, `pull_request_review` submitted (approved, changes requested, commented, case-insensitive state), dismissed and edited, `workflow_run` for deploy (started by CI, pushed, branch mapping, `@ref` path suffix, fallback file names), CI (push, pull request ignored), other workflows, `workflow_job` (failed step, queued), and the three ways an event is ignored.

### `core.apply`

Facts applied in order to one entity (`applyPrFact()` in `pr.ts`, `applyRunFact()` in `run.ts`).

Input is either:

- `{ "entity": "pr", "state": PrState | null, "facts": PrFact[] }`, or
- `{ "entity": "run", "state": RunState | null, "ids": { "runId", "attempt" }, "facts": RunFact[] }`.

`state` null means no stored state yet. The facts are applied one after another, each to the result of the one before.

Output: a PR or run with no state returns `{ "state": null }`, with no `phase` or `visible`. Otherwise, `{ "state", "phase" }` for a PR, where `phase` is `prPhase(state)`, or `{ "state", "visible" }` for a run, where `visible` is `runVisible(state)` (whether a card is posted at all).

Rules the cases pin down: a fact whose `id` is already in `applied` changes nothing, and `applied` keeps the last 200 ids for a PR and 400 for a run. A PR snapshot only replaces the stored one when its `at` is not older, and then only the fields it carries. A reviewer's state only moves for a fact not older than the last one for that reviewer. The timeline is sorted by `at`, keeps the last 10 events and counts the dropped ones in `earlier`. A run or job never moves back from `completed` to `in_progress` to `queued` (rank 2, 1, 0), and a run at the same rank moves only when its `updatedAt` is not older. A job remembers `seen`, the `at` of its first fact. Job keys in `jobs` are the job id as a decimal string.

### `core.incident`

A completed run checked against its incident (`onRunCompleted()` in `incidents.ts`), on a real SQLite database.

Input:

| Field | Type | Meaning |
|---|---|---|
| `now` | integer | The time of the check (opened, resolved and updated times) |
| `runKey` | string | The run's entity key, `run:<repo id>:<run id>:<attempt>` |
| `state` | `RunState` | The run's state after its facts were applied |
| `incidents` | rows | The `incidents` table before the check |
| `merges` | rows | The `merges` table (merge commits of merged PRs) |

The tables are the Worker's schema in the GitNotify monorepo, from `cloud/migrations/0004_core_and_discord.sql`. Rows use the column names as keys, with every column present and SQL `NULL` as null. The runner applies all migrations in `cloud/migrations/` in the GitNotify monorepo to an empty database, inserts the given rows as they are, runs the check, then reads the table back.

Output: `{ "outcome", "incidents" }`. `outcome` is `{ view?, facts, intents }`: the `IncidentView` the run's own card shows, follow-up facts (the failed runs' cards learn who fixed them, a line on the PR's timeline) and intents (`incident_opened` for the owner and the PR author, `incident_resolved` for the owner). `incidents` is the whole table afterwards, every column, ordered by `id`.

Covered: a first failure owned by the pusher or by the merger of the commit, a later failure that adds to it, a retry of the opening run, the green run that resolves it and its retry, a green run with nothing broken, a reopen after a resolution, a retried failure on a resolved incident, cancelled and pull-request runs, and a deploy started by CI whose merge is found by the PR number in its title.

### `core.ownership`

Someone takes or hands over an incident (`ownershipFollowUps()` in `cloud/src/shared/ownership.ts` in the GitNotify monorepo). The database update before it is not part of the case.

Input: `{ "row", "interaction", "clicker", "newOwner" }`. `row` is the incident row with the new owner already written. `interaction` is the platform's interaction id. `clicker` and `newOwner` are GitHub logins.

Output: `{ facts, intents }`: the incident view for the first and last failed runs, a line on the PR's timeline when the incident came from a PR, and an `incident_handed` intent when the new owner is not the clicker (compared case-insensitively). Fact ids start with `own:<interaction>`.

### `core.digest`

The digest's selection (`buildDigest()` in `digest.ts`).

Input: `{ "now", "since", "reader"?, "prs", "incidents" }`. `prs` are stored PR states, `incidents` incident rows (without `updated_at`). `reader` is a GitHub login for a personal digest, absent for a team digest.

Output: a `Digest`, `{ at, since, reader?, open, resolved, reviews, changes }`. Open incidents are sorted longest broken first, resolved ones by resolution time, PR lists by `since`, oldest first.

### `render.pr`, `render.run`, `render.intent`, `render.digest`

Platform cards. Every input has `platform`, one of `discord`, `slack` or `telegram`, which is also the case's folder.

| Kind | Input besides `platform` | Worker function per platform |
|---|---|---|
| `render.pr` | `state`: `PrState` | `renderPr`, `renderSlackPr`, `renderTelegramPr` |
| `render.run` | `state`: `RunState`, `options`? | `renderRun`, `renderSlackRun`, `renderTelegramRun` |
| `render.intent` | `intent`: `Intent`, `options`? | `renderIntent`, `renderSlackIntent`, `renderTelegramIntent` |
| `render.digest` | `digest`: `Digest`, `tz`, `slot` | `renderDigest`, `renderSlackDigest`, `renderTelegramDigest` |

`options` is `{ "interactive"?: boolean, "people"?: string[] }`: whether ownership buttons are drawn, and the GitHub logins linked in that server, workspace or group, in the order they are offered. Absent means not interactive. `slot` is the scheduled time the digest is for.

Output is the exact message body the Worker sends, without the channel, thread or message ids:

- Discord: `{ flags: 32768, allowed_mentions: { parse: [] }, components: [container] }`, Components V2 with one container of text displays (type 10), separators (type 14) and action rows (type 1) of link (style 5) or ownership (style 1 or 2) buttons.
- Slack: `{ attachments: [{ color, blocks, fallback }] }`, Block Kit sections, dividers, context and actions blocks, every mrkdwn text `verbatim: true`.
- Telegram: `{ text, reply_markup? }`, HTML text for `parse_mode: "HTML"` and an inline keyboard, `reply_markup` absent when there are no buttons.

A `render.run` output is `null` when the run is not shown (`runVisible` is false).

Covered: PR phases (open, waiting on people and a team, changes requested, approved and merged, closed, draft), a 13 event timeline with its earlier marker, a long title, a hostile title and branch, deploy runs (started by CI with Open PR and Open site, pushed, cancelled, skipped and hidden), CI runs (failed, open incident with and without ownership buttons, fixed by, fixes, running on a second attempt with jobs in three states, hostile names everywhere), every intent kind, and team and personal digests.

### `render.text`

The escaping functions on their own.

Input: `{ "platform", "fn", "text", "max"? }`. `fn` is `text` (Discord `md()`, Slack `mrkdwn()`, Telegram `html()`) or `code` (each platform's inline code). `max` is the clip limit, default 200 for `text` and 100 for `code`.

Output: the escaped string.

What each does, for orientation (the cases are the authority):

- All `text` functions fold every run of whitespace to one space, trim, then clip, then escape.
- Discord `md()` puts a backslash before each of `` \ * _ ~ ` | > # [ ] ( ) < : @ - ``. Discord `code()` drops backticks, clips and wraps the result in backticks.
- Slack `mrkdwn()` escapes `&`, `<` and `>` as `&amp;`, `&lt;` and `&gt;`. Slack `code()` drops backticks, clips, escapes the same three and wraps in backticks.
- Telegram `html()` escapes `&`, `<` and `>` the same way and puts a word joiner (U+2060) after every `@`. Telegram `code()` is `<code>` around `html()`.

## Writing a loader

1. Walk `tests/golden/` for `*.json` files.
2. Dispatch on `kind`, run your implementation on `input`.
3. Serialise your result to JSON with absent optionals left out and compare it to `output` as described under *Comparing*.

Run every case under the fixed clock and with a fresh database per `core.incident` case.
