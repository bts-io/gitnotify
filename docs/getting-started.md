# Getting started

This is the shortest path to live cards with the hosted GitNotify. It takes three steps: install the GitHub App, add GitNotify to your chat, and have your teammates link themselves. Setting up a chat needs someone who administers both the chat and the repositories.

If you want to run GitNotify on your own server instead, read [Self-hosting](self-hosting.md).

## 1. Install the GitHub App

GitNotify receives GitHub events through its GitHub App, **gitnotify-bot**.

1. Open https://github.com/apps/gitnotify-bot and choose **Install**.
2. Pick the organisation or account that owns your repositories.
3. Choose **All repositories** or **Only select repositories**. GitNotify can only follow repositories the app is installed on.

The app asks for read access to pull requests and Actions, and nothing else. [The GitHub App](github-app.md) lists what it receives.

You can also skip this step and install the app later from the repository picker. When you connect GitHub from your chat, the picker has a link to install GitNotify on another account or repository, and brings you back afterwards.

## 2. Add GitNotify to your chat

Pick the chat your team uses. Each one takes a few commands. The full page for each has every command and option.

### Discord

You need **Manage Server** in the Discord server.

1. Add GitNotify with the invite link: https://discord.com/oauth2/authorize?client_id=1552402417423745025&scope=bot%20applications.commands&permissions=805391376&integration_type=0
2. Run `/github connect`, open the one-time link, sign in to GitHub and pick the repositories to follow.
3. Run `/setup`. Choose the repositories, a layout and which roles may read the channels. The bot builds private channels and cards start flowing.

New commands can need a Discord reload (Ctrl+R) before they appear. See [Discord](discord.md).

### Slack

You need to be a workspace admin or owner, or the person who installs GitNotify.

1. Open https://api.gitnotify.app/slack/install and choose a workspace.
2. Run `/gitnotify connect`, open the one-time link, sign in to GitHub and pick the repositories to follow.
3. Run `/gitnotify setup`. GitNotify creates two private channels per repository and invites you.
4. Invite your team to the new channels from Slack.

See [Slack](slack.md).

### Telegram

You need to be a creator or administrator of the group.

1. Make a **private** group (no public link) and turn on **Topics** in its settings.
2. Add [@gitnotify_app_bot](https://t.me/gitnotify_app_bot) to the group, then make it an admin with **Manage Topics**.
3. Run `/connect`. The bot sends you a one-time sign-in link by private message. If it can't message you yet, press **Start** in a chat with the bot and run `/connect` again.
4. Run `/setup`. GitNotify makes an activity topic and a deploys topic per repository.

See [Telegram](telegram.md).

## 3. Have your teammates link themselves

Cards update for everyone, but GitNotify only notifies people who have linked their GitHub account in that server, workspace or group. Ask each teammate to run:

| Chat | Link | Choose how to be notified |
| --- | --- | --- |
| Discord | `/link` | `/notify how:` mention, dm or off |
| Slack | `/gitnotify link` | `/gitnotify notify mention`, `dm` or `off` |
| Telegram | `/link` | `/notify mention`, `dm` or `off` |

Linking opens a GitHub sign-in that reads only who you are. Mentions are the default. [Notifications and linking](notifications.md) explains who is notified about what.

## Next steps

- Turn on a team digest, or your own, with `/digest` in Discord or Telegram or `/gitnotify digest` in Slack. See [Digests and email](digests.md).
- Name your workflows so GitNotify recognises them: CI in `ci.yml` and deploys in `deploy.yml`. See [Live cards](cards.md#which-workflows-are-shown).
- If something doesn't show up, read [Troubleshooting](troubleshooting.md).
