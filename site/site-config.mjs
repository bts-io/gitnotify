export const siteUrl = "https://gitnotify.app";
export const title = "GitNotify";
export const logo = { mark: "/logo-mark.png", alt: title };
export const tagline = "Less noise. Clear ownership.";
// What the product is, in a few words: the page title and the social card title, where the motto would say nothing.
export const summary = "GitHub notifications for Discord, Slack and Telegram";
export const description = "GitHub pull requests, CI and deploys as live cards in Discord, Slack and Telegram, with an owner for every broken run and notifications only for review work and incidents.";
// The source: one public repository holding the Worker, the self-hosted server, the docs and this site.
export const repo = "https://github.com/bts-io/gitnotify";
export const ogImage = new URL("/og-image.png", siteUrl).href;
export const ogImageAlt = `${title}: ${tagline}`;

// The hosted GitNotify's entry points. The docs explain each one.
export const install = {
  githubApp: "https://github.com/apps/gitnotify-bot",
  discord: "https://discord.com/oauth2/authorize?client_id=1552402417423745025&scope=bot%20applications.commands&permissions=805391376&integration_type=0",
  slack: "https://api.gitnotify.app/slack/install",
  telegram: "https://t.me/gitnotify_app_bot",
};
