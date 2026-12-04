# Troubleshooting

Start with the status command in your chat: `/gitnotify status` in Discord or Slack, `/status` in Telegram. It shows what is followed, what needs repair or is paused, and what is still missing.

## Cards stopped and status says needs repair

GitNotify pauses a route instead of retrying when it can no longer post where the cards go:

| Chat | Usual cause | Fix |
| --- | --- | --- |
| Discord | the channel, category or webhook was deleted, or the bot lost access to the channel | `/gitnotify repair` |
| Slack | the channel was deleted, archived, made public, or GitNotify was removed from it | `/gitnotify repair`, then invite your team to the new channel |
| Telegram | the topic was deleted | `/repair` |

Repair never widens access. In Discord it rebuilds what is missing and puts back the access you chose. If GitNotify can no longer see a channel, it builds a new one and asks you to delete the old one. In Slack, a channel made public is left alone and a new private one replaces it. See [Discord](discord.md#repair), [Slack](slack.md#repair) and [Telegram](telegram.md#cards-topics-and-repair).

## Status says paused

A route shown as paused, not needing repair, usually means GitHub access was suspended: someone suspended the GitHub App's installation for that account. Repair doesn't change this. Unsuspend the installation on GitHub and the routes resume.

If the GitHub App was **uninstalled**, or the repository was removed from the installation, its routes are removed. Install the app again, then run the connect and setup commands again.

## A repository isn't offered when connecting

The repository picker shows only repositories where **both** are true:

- the GitHub App is installed on the repository. If the app was installed for selected repositories only, add this one on GitHub
- you are an **admin** of the repository on GitHub. Write access is not enough

If the app isn't installed on that account at all, use the link on the picker page to install GitNotify on another account or repository. It brings you back afterwards.

## The sign-in link doesn't work

Sign-in links work once, last 10 minutes and are bound to the chat and the person who asked. They are also bound to the browser that first opened them. Run the command again for a new link, and open it in one browser.

## A Discord command doesn't appear

New or changed slash commands can take a Discord reload to appear. Press **Ctrl+R** (or **Cmd+R** on a Mac), or restart the app.

## A management command says you aren't allowed

| Chat | Needs |
| --- | --- |
| Discord | Manage Server |
| Slack | a workspace admin or owner, or the person who installed GitNotify |
| Telegram | the group's creator or an administrator |

Connecting repositories also needs admin permission on them in GitHub.

## Telegram says the group is refused

GitNotify only works in **private** groups. A group with a public link (a `t.me/<name>` username) could be read by anyone, so the bot refuses it and records nothing. A group that turns public later is paused, and its data is deleted after 30 days.

Remove the group's public link in its settings, then run a command such as `/status` to bring it back.

## Telegram says it can't tell which admin sent the command

You sent the command as an **anonymous admin**, and Telegram hides who sent it, so GitNotify can't check your role. Turn **Remain anonymous** off for a moment in your admin settings, run the command, then turn it back on. Or ask another admin.

## Telegram says it can't message you

A Telegram bot can't message someone first. Sign-in links, relay secrets and DM notifications need you to have opened a chat with the bot once:

1. Press the **Open GitNotify** button in the bot's reply, or open [@gitnotify_app_bot](https://t.me/gitnotify_app_bot).
2. Press **Start**.
3. Go back to the group and run the command again.

## Telegram doesn't answer a command

- Every command is limited to five a minute per group, and over the limit the bot stays silent rather than use the group's message budget. Wait a minute.
- In a group with several bots, address the command to GitNotify: `/status@gitnotify_app_bot`. A command addressed to another bot is ignored.
- In a private chat with the bot, only `/help` works. GitNotify works in groups.

## Telegram cards go to the group instead of topics

Topics are off, or the bot can't manage them. Turn **Topics** on in the group settings, make the bot an admin with **Manage Topics**, then run `/repair` to move the routes into topics.

## I'm not being notified

Check, in order:

1. **You are linked in that server, workspace or group.** Links are per space. Run `/link` (or `/gitnotify link`).
2. **The event notifies anyone.** Only review requests, review results and incidents do. A review requested from a team notifies nobody. See [Notifications and linking](notifications.md).
3. **Your choice isn't off.** Set it with `/notify` (or `/gitnotify notify`).
4. **You can see the channel.** A mention lands in the repository's channel or topic. In Slack, someone has to invite you to GitNotify's private channels. In Discord, your role has to be one of those allowed to read them.
5. **Your GitHub login matches.** GitNotify notifies the GitHub account you linked. If you linked a different account, link again.

For DMs:

- **Discord** can only deliver a DM if you share a server with the bot and allow direct messages from server members. Otherwise the DM is dropped.
- **Telegram** needs you to have pressed Start in a chat with the bot.

## Too many rate-limit replies

Setup, connect, link and a few other admin commands are limited to five a minute per space and person. The full lists are on the [Discord](discord.md#commands), [Slack](slack.md#commands) and [Telegram](telegram.md#commands) pages. If you see "slow down", wait a minute and try again.

## A digest didn't arrive

- A digest is **skipped when there is nothing to say**.
- Digests are checked every 15 minutes, so one can arrive up to a quarter of an hour after its time.
- A digest covers only repositories routed to that space whose routes are not paused.
- If you run forget-me, it removes your personal digest in that chat. A personal digest also needs an active link to send. After linking again, check your schedule.
- If the team digest channel was deleted or made public, run the team digest command again: `/digest channel` in Discord, `/gitnotify digest team` in Slack, `/digest team` in Telegram. Slack's repository repair doesn't cover the digest channel.

## Email digests stopped or the relay test failed

The status command shows the relay as pending, active or paused. GitNotify pauses a relay after three failed sends in a row, or at once if the relay rejects the secret.

| Message or answer | Cause | Fix |
| --- | --- | --- |
| bad signature or stale timestamp (`401`) | the relay's `GITNOTIFY_SECRET` doesn't match the latest secret | run the email command without an address for a new secret, put it in the relay, then test again |
| no recipient (`404`) | the reader's GitHub login isn't in the relay's `RECIPIENTS` | add it, using the login they linked with |
| nothing answered at `/digest` | the address isn't the relay's | give the relay's own `https://` address, with no port |
| daily cap reached (`429`) | the reader hit `DAILY_CAP` | wait until tomorrow, or raise the cap |
| Cloudflare refused the email (`502`) | the address isn't verified (Free plan) or not on the binding's allow list | verify the address, or add it to `allowed_destination_addresses` |

After fixing it, run the email command with the relay's address to test and resume. See [Email relay](email-relay.md).

## Contact support

For help with hosted GitNotify, email [support@gitnotify.app](mailto:support@gitnotify.app).

## Self-hosted problems

For a self-hosted server, also check its health URL, logs and admin routes. See [Operations](self-hosting-operations.md). A route that answers `503` usually means a required setting is missing ([Configuration](self-hosting-configuration.md)).
