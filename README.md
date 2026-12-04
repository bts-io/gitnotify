<p align="center">
  <img alt="GitNotify" src="assets/horizontal-light.png#gh-light-mode-only" width="420">
  <img alt="GitNotify" src="assets/horizontal-dark.png#gh-dark-mode-only" width="420">
</p>

<p align="center">
  GitHub pull requests, CI and deploys as live cards in Discord, Slack and Telegram, with an owner for every broken build.
</p>

<p align="center">
  <img alt="Licence GPL-3.0-or-later" src="https://img.shields.io/badge/licence-GPL--3.0--or--later-F97316?style=flat-square">
  <img alt="Discord, Slack and Telegram" src="https://img.shields.io/badge/chat-Discord%20%C2%B7%20Slack%20%C2%B7%20Telegram-1F2937?style=flat-square">
  <a href="https://github.com/bts-io/gitnotify/releases"><img alt="Release" src="https://img.shields.io/github/v/release/bts-io/gitnotify?style=flat-square"></a>
  <a href="https://gitnotify.app/docs/"><img alt="Docs" src="https://img.shields.io/badge/docs-gitnotify.app-22D3EE?style=flat-square&labelColor=0B1220"></a>
</p>

<p align="center">
  <a href="https://github.com/apps/gitnotify-bot"><img alt="Install the GitHub App" src="https://img.shields.io/badge/Install_the-GitHub_App-181717?style=for-the-badge&logo=github&logoColor=white"></a>
  <a href="https://discord.com/oauth2/authorize?client_id=1552402417423745025&scope=bot%20applications.commands&permissions=805391376&integration_type=0"><img alt="Add to Discord" src="https://img.shields.io/badge/Add_to-Discord-5865F2?style=for-the-badge&logo=discord&logoColor=white"></a>
  <a href="https://api.gitnotify.app/slack/install"><img alt="Add to Slack" src="https://img.shields.io/badge/Add_to-Slack-4A154B?style=for-the-badge&logo=slack&logoColor=white"></a>
  <a href="https://t.me/gitnotify_app_bot"><img alt="Add to Telegram" src="https://img.shields.io/badge/Add_to-Telegram-26A5E4?style=for-the-badge&logo=telegram&logoColor=white"></a>
</p>

## What it does

GitNotify turns pull requests, CI runs and deploys into cards that are edited in place as things change, instead of a new message for every event. One card per pull request follows it from opened to merged, with each reviewer's state and the latest events. One card per CI or deploy run shows every job, how long it took and the step that failed.

When a run fails on a pushed branch, GitNotify opens an incident and makes whoever merged the change its owner. The card carries buttons to take it or hand it over, and the next green run resolves it. People are only notified about review work and incidents, as a mention, a DM or not at all, and only once they have linked themselves. Everything else is a silent card edit. Scheduled digests (team or personal, in chat or by email) sum up what is broken and what is waiting for review.

```mermaid
flowchart TB
  gh["GitHub: pull requests, CI, deploys"] -->|"signed webhooks"| core["GitNotify: PR, run and incident state"]
  core -->|"live cards"| chat["Discord, Slack and Telegram"]
  core -->|"digests"| em["Email"]
```

GitNotify never reads chat messages. It uses no Discord gateway or message content, no Slack message scopes, and keeps Telegram privacy mode on. A repository only reaches a server, workspace or group after someone proves they administer it on GitHub. Buttons only change GitNotify's own owner. Nothing in chat approves, merges, re-runs or deploys anything in GitHub. See [What GitNotify reads](https://gitnotify.app/docs/security/privacy/).

## Screenshots

<details>
<summary>Pull request card (Discord)</summary>

<img alt="Pull request card in Discord" src="https://gist.githubusercontent.com/h1n054ur/2fb6adbbda52d4e61a42a7c15689fbb1/raw/discord-pr.png" width="432">

One card per pull request, edited in place from opened to merged.

</details>

<details>
<summary>Incident with an owner (Discord)</summary>

<img alt="Failed CI run with owner buttons in Discord" src="https://gist.githubusercontent.com/h1n054ur/2fb6adbbda52d4e61a42a7c15689fbb1/raw/discord-incident.png" width="630">

A failed run on `main`: the owner is whoever merged the change, the failing step is named, and the buttons take or hand over the incident.

</details>

<details>
<summary>Deploy run (Discord)</summary>

<img alt="Deploy run card in Discord" src="https://gist.githubusercontent.com/h1n054ur/2fb6adbbda52d4e61a42a7c15689fbb1/raw/discord-deploy.png" width="615">

Every job with its duration, plus links to the run, the pull request and the deployed site.

</details>

<details>
<summary>Team digest (Discord)</summary>

<img alt="Team digest in Discord" src="https://gist.githubusercontent.com/h1n054ur/2fb6adbbda52d4e61a42a7c15689fbb1/raw/discord-digest.png" width="615">

What is broken, what is waiting for review and what was fixed since the last digest. Skipped when there is nothing to say.

</details>

<details>
<summary>Slack</summary>

<img alt="Pull request card in Slack" src="https://gist.githubusercontent.com/h1n054ur/2fb6adbbda52d4e61a42a7c15689fbb1/raw/slack-pr.png" width="637">

<img alt="Failed CI run with owner buttons in Slack" src="https://gist.githubusercontent.com/h1n054ur/2fb6adbbda52d4e61a42a7c15689fbb1/raw/slack-incident.png" width="632">

The same pull request and incident cards, in Block Kit.

</details>

<details>
<summary>Telegram</summary>

<img alt="Pull request card in Telegram" src="https://gist.githubusercontent.com/h1n054ur/2fb6adbbda52d4e61a42a7c15689fbb1/raw/telegram-pr.png" width="478">

<img alt="Failed CI run with owner buttons in Telegram" src="https://gist.githubusercontent.com/h1n054ur/2fb6adbbda52d4e61a42a7c15689fbb1/raw/telegram-incident.png" width="478">

The same cards in a Telegram group, one topic per repository and kind.

</details>

## Quick start

There are three ways to run GitNotify. All three serve many Discord servers, Slack workspaces and Telegram groups at once, and setup happens from chat.

- **Hosted:** install the GitHub App and add the bot to Discord, Slack or Telegram from [gitnotify.app](https://gitnotify.app). It is free, with no paid tier. Start with [Getting started](https://gitnotify.app/docs/getting-started/).
- **Your own Cloudflare account:** deploy the Worker in [`cloud/`](cloud/), one Worker with D1, Queues and Durable Objects. Its [`wrangler.jsonc`](cloud/wrangler.jsonc) is the template, and [Development](https://gitnotify.app/docs/reference/development/) covers the setup.

  [![Deploy to Cloudflare](https://deploy.workers.cloudflare.com/button)](https://deploy.workers.cloudflare.com/?url=https://github.com/bts-io/gitnotify/tree/main/cloud)
- **Self-hosted:** run the SQLite-backed server with `ghcr.io/bts-io/gitnotify:latest` or a Linux binary for AMD64 or ARM64. [Install](https://gitnotify.app/docs/self-hosting/install/) · [GitHub Releases](https://github.com/bts-io/gitnotify/releases)

Then connect repositories and build the channels from chat: `/github connect` and `/setup` in Discord, `/gitnotify connect` and `/gitnotify setup` in Slack, `/connect` and `/setup` in Telegram.

## Docs

Full documentation is at [https://gitnotify.app/docs/](https://gitnotify.app/docs/), written from [`docs/`](docs/).

For questions, ask in [GitHub Discussions](https://github.com/bts-io/gitnotify/discussions).

- Start here: [Overview](https://gitnotify.app/docs/), [Getting started](https://gitnotify.app/docs/getting-started/), [The GitHub App](https://gitnotify.app/docs/getting-started/github-app/)
- Using GitNotify: [Live cards](https://gitnotify.app/docs/guide/cards/), [Incidents and owners](https://gitnotify.app/docs/guide/incidents/), [Notifications and linking](https://gitnotify.app/docs/guide/notifications/), [Digests and email](https://gitnotify.app/docs/guide/digests/), [Email relay](https://gitnotify.app/docs/guide/email-relay/)
- Integrations: [Discord](https://gitnotify.app/docs/discord/), [Slack](https://gitnotify.app/docs/slack/), [Telegram](https://gitnotify.app/docs/telegram/)
- Self-hosting: [Overview](https://gitnotify.app/docs/self-hosting/), [Install](https://gitnotify.app/docs/self-hosting/install/), [Configuration](https://gitnotify.app/docs/self-hosting/configuration/), [Public URL](https://gitnotify.app/docs/self-hosting/public-url/), [Operations](https://gitnotify.app/docs/self-hosting/operations/)
- Security and privacy: [What GitNotify reads](https://gitnotify.app/docs/security/privacy/), [Security model](https://gitnotify.app/docs/security/model/), [Data and retention](https://gitnotify.app/docs/security/data/)
- Reference: [How it works](https://gitnotify.app/docs/reference/how-it-works/), [Troubleshooting](https://gitnotify.app/docs/reference/troubleshooting/), [Development](https://gitnotify.app/docs/reference/development/)

## Repository layout

| Folder | What it is |
| --- | --- |
| `cloud/` | GitNotify on Cloudflare Workers, with the email relay in `cloud/relay/` |
| `selfhosted/` | self-hosted GitNotify in Rust with SQLite |
| `docs/` | the user guides, published at [gitnotify.app/docs](https://gitnotify.app/docs/) |
| `site/` | the gitnotify.app landing page and docs site |
| `assets/` | the brand: logo, icons and banners |

## Contributing, security and licence

- Contributing: see [CONTRIBUTING.md](CONTRIBUTING.md), which also covers the checks and the data model.
- Security reports: see [SECURITY.md](SECURITY.md).
- Licence: GPL-3.0-or-later, see [LICENSE](LICENSE).
