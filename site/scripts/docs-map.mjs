// One route list drives the generated collection, the Starlight sidebar and the site footer.
// Each entry: [route, source file in ../docs, sidebar label, page description].
export const sections = [
  ["Start here", [
    ["docs", "overview.md", "Overview", "Live cards, incident owners and quiet notifications for GitHub in Discord, Slack and Telegram."],
    ["docs/getting-started", "getting-started.md", "Getting started", "Install the GitHub App, add GitNotify to your chat and connect your first repository."],
    ["docs/getting-started/github-app", "github-app.md", "GitHub App", "What the GitHub App can read, the events it receives and how a repository is proven."],
  ]],
  ["Using GitNotify", [
    ["docs/guide/cards", "cards.md", "Live cards", "The pull request, CI and deploy cards, and how they are edited in place."],
    ["docs/guide/incidents", "incidents.md", "Incidents and owners", "How a failing run opens an incident, who owns it, and how it is handed over and resolved."],
    ["docs/guide/notifications", "notifications.md", "Notifications and linking", "Who is notified about what, and how each person links and chooses mention, DM or off."],
    ["docs/guide/digests", "digests.md", "Digests and email", "Scheduled team and personal summaries, in chat or by email, skipped when there is nothing to say."],
    ["docs/guide/email-relay", "email-relay.md", "Email relay", "Send email digests from your own domain and Cloudflare account on a hosted GitNotify."],
  ]],
  ["Integrations", [
    ["docs/discord", "discord.md", "Discord", "Add the bot, connect repositories, build private channels and use the commands."],
    ["docs/slack", "slack.md", "Slack", "Install the app, connect repositories, build private channels and use /gitnotify."],
    ["docs/telegram", "telegram.md", "Telegram", "Add the bot to a private group, make topics per repository and use the commands."],
  ]],
  ["Self-hosting", [
    ["docs/self-hosting", "self-hosting.md", "Overview", "Run GitNotify on your own Linux host as one binary or container with SQLite."],
    ["docs/self-hosting/install", "self-hosting-install.md", "Install", "Run the self-hosted server with Docker Compose, a Linux binary, or a build from source."],
    ["docs/self-hosting/configuration", "self-hosting-configuration.md", "Configuration", "Every environment variable the self-hosted server reads."],
    ["docs/self-hosting/public-url", "self-hosting-public-url.md", "Public URL", "Give the server a public HTTPS address with a reverse proxy or a tunnel."],
    ["docs/self-hosting/github-app", "self-hosting-github-app.md", "GitHub App", "Create the GitHub App your server receives events and sign-ins from."],
    ["docs/self-hosting/discord", "self-hosting-discord.md", "Discord", "Create your own Discord application and connect it to your server."],
    ["docs/self-hosting/slack", "self-hosting-slack.md", "Slack", "Create your own Slack app from the manifest and connect it to your server."],
    ["docs/self-hosting/telegram", "self-hosting-telegram.md", "Telegram", "Create your own Telegram bot and register its webhook."],
    ["docs/self-hosting/email", "self-hosting-email.md", "Email", "Send digests through built-in SMTP or per-space email relays."],
    ["docs/self-hosting/operations", "self-hosting-operations.md", "Operations", "Backups, upgrades, logs and health checks for a self-hosted server."],
  ]],
  ["Security and privacy", [
    ["docs/security/privacy", "privacy.md", "What GitNotify reads", "GitNotify never reads chat messages. What each integration can and cannot see."],
    ["docs/security/model", "security.md", "Security model", "Signatures, repository proof, least privilege, escaping and encryption at rest."],
    ["docs/security/data", "data-and-retention.md", "Data and retention", "What is stored, for how long, and how to delete it."],
  ]],
  ["Reference", [
    ["docs/reference/how-it-works", "how-it-works.md", "How it works", "The core, the three integrations, ordering, delivery and scale."],
    ["docs/reference/troubleshooting", "troubleshooting.md", "Troubleshooting", "Routes that need repair, missing commands, refused groups and messages that do not arrive."],
    ["docs/reference/development", "development.md", "Development", "Work on the Cloudflare Worker, the self-hosted server and this site."],
  ]],
].map(([label, entries]) => ({
  label,
  pages: entries.map(([slug, source, label, description]) => ({ slug, source, label, description })),
}));

export const pages = sections.flatMap(({ pages }) => pages);

const routes = new Map(pages.map(({ slug, source }) => [source, `/${slug}/`]));
routes.set("README.md", "/docs/");

// Keep repository-relative Markdown links working on the forge. Rewrite them only in
// the rendered site, never in the authored docs or the generated Markdown.
export function remarkGuideLinks() {
  return (tree) => {
    function visit(node) {
      if ((node.type === "link" || node.type === "definition") && node.url) {
        const match = /^(?:\.\/)?([\w-]+\.md)([?#].*)?$/.exec(node.url);
        if (match) {
          const route = routes.get(match[1]);
          if (!route) throw new Error(`No site route for documentation link ${node.url}`);
          node.url = route + (match[2] || "");
        }
      }
      node.children?.forEach(visit);
    }
    visit(tree);
  };
}

// Wide tables scroll sideways at narrow widths. Give keyboard users a focus
// target for that scroll without touching the canonical Markdown.
export function rehypeFocusableTables() {
  return (tree) => {
    function visit(node) {
      if (node.type === "element" && node.tagName === "table") node.properties.tabIndex = 0;
      node.children?.forEach(visit);
    }
    visit(tree);
  };
}
