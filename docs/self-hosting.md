# Self-hosting GitNotify

The self-hosted GitNotify server is one Rust binary or one container. It keeps its state in SQLite and serves Discord, Slack and Telegram from the same process. You do not need a Cloudflare account. Cloudflare Tunnel is one optional way to give the server a public HTTPS address.

## What you need

- A Linux host that can stay online
- Docker with the Compose plugin, or a Linux release binary for AMD64 or ARM64
- A public HTTPS URL that forwards to GitNotify on port 8000
- A GitHub App that you own
- Your own Discord application, Slack app, Telegram bot, or all three

GitNotify does not include these provider accounts or apps. Their credentials stay with your deployment.

## Setup order

Follow the pages in this order:

1. [Install GitNotify](self-hosting-install.md).
2. [Set the environment variables](self-hosting-configuration.md).
3. [Give the server a public URL](self-hosting-public-url.md).
4. [Create the GitHub App](self-hosting-github-app.md).
5. Add [Discord](self-hosting-discord.md), [Slack](self-hosting-slack.md), and [Telegram](self-hosting-telegram.md) as needed.
6. Choose [built-in SMTP or per-space email relays](self-hosting-email.md).
7. Read the [operations guide](self-hosting-operations.md) before the first upgrade or backup.

Finish the GitHub App before testing a chat integration. Repository connections use the GitHub App's OAuth flow and only offer repositories where the app is installed and the signed-in person is an administrator.

Once the server is running, GitNotify behaves the same as the hosted version. [Live cards](cards.md), [incidents](incidents.md), [notifications](notifications.md) and [digests](digests.md) describe what your teams will see, and [How it works](how-it-works.md) describes the moving parts.
