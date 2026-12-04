import { cloudflareTest, readD1Migrations } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

// A throwaway Ed25519 pair: the worker checks interactions with the public half, the tests sign with the private.
const discordKeys = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, [
  "sign",
  "verify",
])) as CryptoKeyPair;
const DISCORD_PUBLIC_KEY = Buffer.from(
  (await crypto.subtle.exportKey("raw", discordKeys.publicKey)) as ArrayBuffer,
).toString("hex");
const TEST_DISCORD_PRIVATE_JWK = JSON.stringify(await crypto.subtle.exportKey("jwk", discordKeys.privateKey));

// Two projects: pure unit tests in Node (cards, signature, Discord responses), and integration tests that run the
// Worker in workerd with a local, migrated D1 and the real queue bindings.
export default defineConfig({
  test: {
    projects: [
      { test: { name: "unit", include: ["tests/unit/**/*.test.ts"], environment: "node" } },
      {
        plugins: [
          cloudflareTest(async () => ({
            wrangler: { configPath: "./wrangler.jsonc" },
            main: "./src/index.ts",
            miniflare: {
              bindings: {
                TEST_MIGRATIONS: await readD1Migrations("./migrations"),
                // wrangler.jsonc is a template with empty vars, so the tests set the ones they read: the hosted
                // GitNotify's public values, which the URLs, command paths and bot mentions in the tests expect.
                PUBLIC_URL: "https://api.gitnotify.app",
                DISCORD_APPLICATION_ID: "1552402417423745025",
                DISCORD_INTERACTIVE: "1",
                TELEGRAM_BOT_USERNAME: "gitnotify_app_bot",
                GITHUB_WEBHOOK_SECRET: "test-webhook-secret",
                DISCORD_PUBLIC_KEY,
                GITNOTIFY_MASTER_KEY: `v1:${Buffer.alloc(32, 7).toString("base64")}`,
                ADMIN_TOKEN: "test-admin-token",
                GITHUB_APP_CLIENT_ID: "Iv-test-client",
                GITHUB_APP_CLIENT_SECRET: "test-client-secret",
                GITHUB_APP_SLUG: "gitnotify-test",
                TEST_DISCORD_PRIVATE_JWK,
                DISCORD_BOT_TOKEN: "test-bot-token",
                SLACK_CLIENT_ID: "test-slack-client",
                SLACK_CLIENT_SECRET: "test-slack-client-secret",
                SLACK_SIGNING_SECRET: "test-slack-signing-secret",
                TELEGRAM_BOT_TOKEN: "123456789:test-telegram-bot-token",
                TELEGRAM_WEBHOOK_SECRET: "test-telegram-webhook-secret",
              },
            },
          })),
        ],
        test: {
          name: "integration",
          include: ["tests/integration/**/*.test.ts"],
          setupFiles: ["./tests/integration/setup.ts"],
        },
      },
    ],
  },
});
