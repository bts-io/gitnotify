# GitNotify documentation

These Markdown files are the canonical source for the GitNotify documentation site (https://gitnotify.app/docs/). Edit them here. The standalone Astro package under `site/` generates its Starlight collection from the routes in `site/scripts/docs-map.mjs`, which also sets each page's sidebar label and description.

- **Start here:** [Overview](overview.md), [Getting started](getting-started.md), [The GitHub App](github-app.md)
- **Using GitNotify:** [Live cards](cards.md), [Incidents and owners](incidents.md), [Notifications and linking](notifications.md), [Digests and email](digests.md), [Email relay](email-relay.md)
- **Integrations:** [Discord](discord.md), [Slack](slack.md), [Telegram](telegram.md)
- **Self-hosting:** [Overview](self-hosting.md), [Install](self-hosting-install.md), [Configuration](self-hosting-configuration.md), [Public URL](self-hosting-public-url.md), [GitHub App](self-hosting-github-app.md), [Discord](self-hosting-discord.md), [Slack](self-hosting-slack.md), [Telegram](self-hosting-telegram.md), [Email](self-hosting-email.md), [Operations](self-hosting-operations.md)
- **Security and privacy:** [What GitNotify reads](privacy.md), [Security model](security.md), [Data and retention](data-and-retention.md)
- **Reference:** [How it works](how-it-works.md), [Troubleshooting](troubleshooting.md), [Development](development.md)

Start each guide with its `# Title` on the first line and no frontmatter, link to other guides by their bare file name (such as `discord.md` or `slack.md#repair`), and use tables, numbered steps and short lists rather than Mermaid or HTML. Update the guide in the same change as any user-facing behaviour it describes. When a guide and the code disagree, the code and its tests are the final authority.
