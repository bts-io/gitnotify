# Data and retention

GitNotify keeps card and routing data, links for people who choose to be notified, and records used to run and audit the service. This page lists what is stored, how long it is kept and how to delete it. For the hosted service, see the [Privacy Policy](https://gitnotify.app/privacy/).

## What is stored

### GitHub state

Keyed by GitHub's numeric ids, shared by every chat that follows a repository:

| Data | Holds |
| --- | --- |
| Pull request state | what the card shows: title, author, branches, size, review states and the latest events, including the first line of a review comment |
| Run state | what the card shows: title, number, attempt, who started it, the first line of the commit message, each job's status and duration, and the step that failed |
| Incidents | repository, kind, branch or environment, owner, the merged pull request, failure count, and when it opened and was resolved |
| Merges | which merge commit belongs to which pull request, who merged it and who wrote it, so a failure can be traced to an owner |
| Installations and repositories | which GitHub App installations exist, their status, and the repositories GitNotify follows |
| Delivery ids | GitHub delivery ids already handled, so a redelivery changes nothing |

Pull request bodies, diffs, logs and full commit messages are never stored.

### Chat state

Scoped to one Discord server, Slack workspace or Telegram group:

| Data | Holds |
| --- | --- |
| The space | its id, name and status (active, removed, or public for a Telegram group), and GitNotify's role there |
| Connected repositories | which repositories an admin proved and connected |
| Routes and layouts | where each repository's cards go: channel or topic ids, and the roles chosen in Discord |
| Card messages | the message id behind each card, so it can be edited |
| Linked people | the chat user id, GitHub user id and login, and the notification choice (mention, DM or off) |
| Digest schedules | team or personal, time zone, times, DM or email, and where the team digest goes |
| Email relay | the relay's address, its secret (sealed), and whether it is tested, active or paused |
| Secrets | Discord webhook URLs and Slack bot tokens, sealed with AES-GCM |

### Other records

| Data | Holds |
| --- | --- |
| Notification ledger | which notification or digest slot was sent to which target, so nothing is sent twice |
| Sign-in sessions | one-time link sessions for connecting and linking, scoped to the platform, space and person |
| Audit trail | administrative actions, such as a repository connected, a person linked or an owner changed: when, the actor, the action and its subject |

### What is not stored

- Ordinary chat messages. See [What GitNotify reads](privacy.md).
- GitHub sign-in tokens. GitNotify uses them and asks GitHub to revoke them.
- Email addresses are kept in the sender's configuration, outside the GitNotify database. That is your team's [email relay](email-relay.md), the Worker's secret configuration for built-in Cloudflare email, or the operator's configuration for self-hosted SMTP.

## How long it is kept

| Data | Kept |
| --- | --- |
| Delivery ids and the notification ledger | 7 days |
| Pull request and run state, posted message ids | 30 days since their last recorded update |
| Merge records | 30 days since the merge |
| Resolved incidents | 30 days since the last update |
| Open incidents | until resolved |
| Sign-in and Slack installation sessions | 10 minutes to use, then deleted by the daily cleanup once they are more than a day past expiry |
| A server, workspace or group that removed GitNotify | 30 days after GitNotify marks it removed, then its integration records are deleted |
| A Telegram group that turned public | 30 days after GitNotify marks it public, then its integration records are deleted |
| Linked people, routes and digest schedules | until removed by one of the ways below |
| Audit trail, GitHub installation and repository records | no automatic expiry |
| Expired Discord setup sessions | until the server is purged |

Retention runs once a day. When GitNotify forgets a card, the message already posted in your chat stays there. It just stops being edited.

## How to delete data

| To remove | Do this |
| --- | --- |
| Your link and personal digest in one space, plus some associated send records | `/forget-me` in Discord, `/gitnotify forget-me` in Slack, or `/forget_me` in Telegram. GitNotify asks you to confirm |
| Your links everywhere | revoke GitNotify in your GitHub settings, under **Settings → Applications → Authorized GitHub Apps** |
| A digest | `/digest off` in Discord or Telegram, `/gitnotify digest off` in Slack |
| A repository's routes | remove the repository from the GitHub App's installation |
| Routes for the repositories recorded under an installation | uninstall the GitHub App. Suspending it pauses the routes instead |
| A whole server, workspace or group | remove GitNotify from it. Its integration records are deleted after the 30-day removal window. Slack wipes the stored bot token when it receives the removal notice |

Removing GitNotify does not delete the messages it already posted. Delete those in your chat if you want them gone.

On a self-hosted server, all of this data lives in the server's SQLite database, under the operator's control. See [Operations](self-hosting-operations.md).
