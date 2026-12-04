import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [
    cloudflareTest(() => ({
      wrangler: { configPath: "./wrangler.jsonc" },
      main: "./src/index.ts",
      miniflare: {
        bindings: {
          GITNOTIFY_SECRET: "test-relay-secret",
          RECIPIENTS: JSON.stringify({ h1n054ur: "hani@example.com", Arsh1a: "arshia@example.com" }),
          FROM: "gitnotify@example.com",
        },
      },
    })),
  ],
  test: { include: ["tests/**/*.test.ts"] },
});
