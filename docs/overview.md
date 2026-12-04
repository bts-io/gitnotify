# GitNotify

GitNotify brings GitHub activity and incident ownership into your team chat. It turns pull requests, CI runs and deploys into **live cards** that are edited in place as things change, instead of a stream of messages that buries the one that matters.

When a CI run or deploy breaks on a pushed branch, GitNotify opens an **incident** and gives it an **owner**: whoever merged the change, or else whoever pushed it. The owner hears about it, the cards say who owns it, and anyone linked can take it or hand it over with a button. When the next run passes, the incident is resolved and the cards say which run fixed it.

GitNotify stays quiet otherwise. It notifies people only about review work and incidents, only if they linked themselves, and only the way each person chose: a mention, a direct message, or nothing. Everything else is a silent card edit.

Setup happens from your chat. There is no web dashboard to log in to.

## The main ideas

| Idea | What it means | Read more |
| --- | --- | --- |
| Live cards | One card per pull request and one per CI or deploy run, edited in place as reviews, commits and jobs change | [Live cards](cards.md) |
| Incident owners | A broken CI run or deploy opens an incident owned by the merger, with buttons to take it or hand it over | [Incidents and owners](incidents.md) |
| Quiet notifications | Only review requests, review results and incidents notify anyone, and only people who linked themselves | [Notifications and linking](notifications.md) |
| Digests | A scheduled summary of what needs attention, for the team or for one person, in chat or by email, skipped when there is nothing to say | [Digests and email](digests.md) |

## Three integrations, one GitHub state

GitNotify works in **Discord**, **Slack** and **Telegram**. All three read the same GitHub state, so a pull request followed in a Discord server and a Slack workspace shows the same thing in both. One GitNotify serves many servers, workspaces and groups, and each is kept separate from the others.

| Integration | Where cards go | Setup |
| --- | --- | --- |
| Discord | private channels the bot builds, a category per repository or one shared category | [Discord](discord.md) |
| Slack | two private channels per repository, `#gn-<repo>-activity` and `#gn-<repo>-deploys` | [Slack](slack.md) |
| Telegram | two topics per repository in a private group, or the group itself | [Telegram](telegram.md) |

GitNotify never reads your chat messages. [What GitNotify reads](privacy.md) explains what each integration can and cannot see.

## Hosted or self-hosted

You can use GitNotify in two ways:

- **The hosted GitNotify.** Install the GitHub App and add GitNotify to your chat. Nothing to run. Email digests go through a small relay in your own Cloudflare account, so your team's addresses stay with you ([Email relay](email-relay.md)).
- **Self-hosted.** Run GitNotify on your own Linux host as one binary or container with SQLite. You create your own GitHub App and your own Discord, Slack or Telegram apps, and can send email through your own SMTP server ([Self-hosting](self-hosting.md)).

Both behave the same in chat. GitNotify is free software under the GNU General Public License, version 3 or later. The source is at https://github.com/bts-io/gitnotify.

## Where to start

- To set up the hosted GitNotify for your team, read [Getting started](getting-started.md).
- To link yourself in a chat where GitNotify is already set up, read [Notifications and linking](notifications.md#link-yourself).
- To run your own, read [Self-hosting](self-hosting.md).
- To check what GitNotify can access before you install it, read [The GitHub App](github-app.md), [What GitNotify reads](privacy.md) and [Security model](security.md).
