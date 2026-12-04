# Contributing

Issues and pull requests are welcome. For a larger change, open an issue first so we can agree on the approach before you build it.

Ask questions in [GitHub Discussions](https://github.com/bts-io/gitnotify/discussions).

Please follow our [Code of Conduct](CODE_OF_CONDUCT.md).

**How this repository works.** GitNotify is developed in a private repository and published here: `main` is a snapshot of it, one squashed commit per update, and releases are tags. A pull request is reviewed here, then applied upstream with its author credited, and arrives in the next snapshot. Its own commit won't appear in `main`, and the pull request is closed with a link to the snapshot that contains it.

**Checks.** Every change keeps these green, in the folders it touches:

```sh
cd cloud && bun install && bunx biome ci . && bun run check && bun run test
cd selfhosted && cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked
```

`cloud/` is the reference implementation, and `selfhosted/` must match it. A change to what the Worker renders or decides updates the golden cases with `bun run golden:export` from `cloud/`, which writes both `cloud/tests/golden/` and `selfhosted/tests/golden/` ([how they work](cloud/tests/golden/README.md)).

**The ground rules** that every change keeps, explained in [What GitNotify reads](https://gitnotify.app/docs/security/privacy/) and the [Security model](https://gitnotify.app/docs/security/model/):

- The core (GitHub state, incidents, digests) never imports Discord, Slack or Telegram code, and the three integrations never import each other.
- GitNotify never reads chat messages: no Discord gateway or message content, no Slack message scopes, Telegram privacy mode on.
- Text from GitHub is escaped by each platform's renderer, and only people who linked themselves are ever mentioned or messaged.
- Logs hold ids and outcomes, never titles, bodies or secrets.

**Commits** read `type(scope): plain sentence`, for example `fix(slack): keep the card's colour after a repair`.

By contributing, you agree that your contribution is licensed under the GNU General Public License, version 3 or later, like the rest of GitNotify.

## Cut a release

Add or update the `[X.Y.Z]` section in `CHANGELOG.md` and set its date on release day. Set the same version in `selfhosted/Cargo.toml` and update `selfhosted/Cargo.lock` with `cargo update -p gitnotify` from `selfhosted/`. Tag that commit on `main` as `vX.Y.Z` and push the tag. GitHub publishes the changelog notes, Linux binaries, `SHA256SUMS` and the container image.

Use `vX.Y.Z-rc.N` for a release candidate and keep the crate version at `X.Y.Z`. The workflow uses the candidate's changelog section if present and the `X.Y.Z` section otherwise.

## Data model

The Worker keeps its state in one D1 database.

```mermaid
erDiagram
  repo_settings ||--o{ entities : "tracked repo"
  repo_settings ||--o{ incidents : has
  repo_settings ||--o{ merges : has
  installations ||--o{ repos : covers
  discord_guilds ||--o{ discord_guild_repos : "connected (proven admin)"
  discord_guilds ||--o{ discord_routes : has
  discord_guilds ||--o{ discord_webhooks : has
  discord_guilds ||--o{ discord_layouts : "built by /setup"
  discord_guilds ||--o{ discord_people : links
  entities ||--o{ discord_messages : "shown as"
  entities {
    text key PK "pr:repo:n / run:repo:id:attempt"
    int version "compare-and-swap"
  }
  incidents {
    int id PK
    text key "repo:kind:scope"
    text owner
  }
  discord_routes {
    text guild_id PK
    int repo_id PK
    text kind PK "activity / deploys"
    int paused
    int needs_repair
  }
  discord_webhooks {
    text channel_id PK
    text url_ciphertext "AES-GCM"
  }
  discord_people {
    text guild_id PK
    text discord_user_id PK
    int github_user_id
    text notify "mention / dm / off"
  }
  discord_guilds {
    text guild_id PK
    text status "active / removed"
  }
```

The remaining tables:

- **Shared:** `deliveries` (de-duplication), `repos`, `sends` (the notification ledger and digest claims), `link_sessions` (one-time links scoped by platform and space), `audit`.
- **Discord:** `setup_sessions` (the `/setup` and `/gitnotify access` wizard), `discord_digests` (digest schedules: team or person, zone, times, next send), `discord_email_relays` (a server's relay address and sealed secret).
- **Slack:** `slack_workspaces` (install and sealed bot token), `slack_install_sessions`, `slack_workspace_repos` (proven repositories), `slack_layouts` (built channels), `slack_routes`, `slack_messages` (card timestamps), `slack_people`, `slack_digests` and `slack_email_relays`. Workspace state uses `team_id`.
- **Telegram:** `telegram_groups` (groups the bot is in, its role there and whether the group is active, public or removed, migration 0019), `telegram_group_repos` (proven repositories) and `telegram_routes` (where each repository's cards go, a topic id or the group itself, 0020), `telegram_messages` (the message id behind each card, 0021), `telegram_people` (links and notification choices, 0022), `telegram_digests` and `telegram_email_relays` (schedules and a group's sealed relay secret, 0023). Group state uses `chat_id`.

### Retention

- delivery ids and the notification ledger: **7 days**.
- entity state, card messages, merges and resolved incidents: **30 days** since the last update. Successful card edits refresh retention in all three integrations. The messages already posted in chat remain there.
- a server, workspace or group that removed GitNotify: **30 days**, then its integration data is deleted. Slack wipes the bot token immediately on removal. A Telegram group that turned public is treated the same way.

