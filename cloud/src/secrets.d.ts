// Secrets are not in wrangler.jsonc, so `wrangler types` only sees them when a local .dev.vars exists. Declared here
// so CI typechecks the same way; at runtime any of them may still be unset, and the code checks before use.
interface Secrets {
  GITHUB_WEBHOOK_SECRET: string;
  DISCORD_BOT_TOKEN: string;
  /** "v1:<base64 32 bytes>[,v2:…]": encrypts per-server secrets (webhook URLs) at rest. */
  GITNOTIFY_MASTER_KEY: string;
  /** The GitHub App's OAuth client secret (the /github connect sign-in). */
  GITHUB_APP_CLIENT_SECRET: string;
  /** Bearer token for /admin/* (operator tooling until Discord setup exists). */
  ADMIN_TOKEN: string;
  /** The Slack app's OAuth client secret ("Add to Slack", oauth.v2.access). */
  SLACK_CLIENT_SECRET: string;
  /** The Slack app's signing secret: every request from Slack is checked with it. */
  SLACK_SIGNING_SECRET: string;
  /** The Telegram bot's token from @BotFather (Bot API calls). */
  TELEGRAM_BOT_TOKEN: string;
  /** Given to setWebhook as secret_token: every update from Telegram carries it in X-Telegram-Bot-Api-Secret-Token. */
  TELEGRAM_WEBHOOK_SECRET: string;
  /** Built-in email: GitHub login → address, as JSON, for servers in EMAIL_GUILDS. Optional. */
  EMAIL_RECIPIENTS?: string;
  /** The operator channel's webhook: install notices and the daily digest. Optional, nothing is sent without it. */
  OPS_WEBHOOK_URL?: string;
}
interface Env extends Secrets {}
declare namespace Cloudflare {
  interface Env extends Secrets {}
}
