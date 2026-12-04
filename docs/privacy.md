# What GitNotify reads

GitNotify does not read chat history or use ordinary chat messages. It posts and edits its own cards, answers its own commands and buttons, and learns about your repositories from GitHub webhooks. This page lists what each part can and cannot see. For the hosted service, see the [Privacy Policy](https://gitnotify.app/privacy/).

## In your chat

| Integration | What GitNotify receives | What it never receives |
| --- | --- | --- |
| Discord | slash commands and button presses sent to its signed interactions endpoint, and a notice when the app is added to a server | messages. It has no gateway connection and asks for no intents |
| Slack | `/gitnotify` commands, button presses, and two lifecycle events: `app_uninstalled` and `tokens_revoked` | messages. It has no scope that reads messages, no user token and no message subscriptions |
| Telegram | commands, replies to its own messages, button presses and changes to its own membership. Telegram can also deliver ordinary messages, for example when the bot is a group admin | chat history. Privacy mode is on. GitNotify drops unmatched updates without storing or logging the message text |

GitNotify does look up a few things it needs to work:

- **Roles.** Before a management command, it checks the caller's role: Manage Server in Discord, workspace admin or owner in Slack (`users:read`), creator or administrator in a Telegram group.
- **Its own channels.** In Discord, it reads back the channels and permissions it built, to check they are still private. In Slack, it checks the private channels it is in (`groups:read`, which does not include message history). In Telegram, it knows its own role and whether Topics are on.

A Telegram group with a public link is refused outright, because anyone could read the cards there.

## From GitHub

The GitHub App receives webhooks for pull requests, reviews, workflow runs and workflow jobs, plus installation lifecycle events. It has read-only access to pull requests and Actions, and holds no key to act as the app. See [The GitHub App](github-app.md).

From those events, GitNotify keeps what the cards show: titles, logins, branches, counts, review states, job names, the step that failed, the first line of a review comment and the first line of a commit message. It also keeps the ids and state needed to route updates and track incidents. It never stores pull request bodies, diffs or build logs. See [Data and retention](data-and-retention.md).

## From your GitHub account

GitNotify asks you to sign in to GitHub in two cases:

| When | What it reads | Then |
| --- | --- | --- |
| Connecting repositories (`/github connect`, `/gitnotify connect`, `/connect`) | your user id and login, the app's installations you can see, and the repositories on them where you are an admin | requests token revocation |
| Linking yourself (`/link`, `/gitnotify link`) | your user id and login from `/user` | requests token revocation |

GitNotify asks GitHub to revoke the sign-in token after using it and does not store it.

## In logs

Routine logs carry ids, outcomes and operational details such as event types, repository names and error descriptions. Cloudflare also records request and invocation details.

## Email

On the hosted GitNotify, teams send email through their own [email relay](email-relay.md). GitNotify sends the reader's GitHub login and the digest. The relay, in your Cloudflare account, looks up the address. In spaces enabled for built-in email, the Worker instead looks up the address from its secret configuration and sends through Cloudflare Email Service.

On a self-hosted server with built-in SMTP, the operator keeps a list mapping GitHub logins to addresses in the server's configuration ([Email on a self-hosted server](self-hosting-email.md)).

## Who can see the cards

Cards go only to places that are private by default:

- Discord channels deny `@everyone`. Only the roles chosen at setup can read them.
- Slack channels are private. Only the people you invite can read them.
- Telegram groups must be private.

Repair never widens access. A personal digest holds only what involves its reader. The whole picture, including private repositories, goes only to the team digest in a private place.
