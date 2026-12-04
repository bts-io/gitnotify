# GitNotify email relay

**Your team's own sender for GitNotify's email digests.** GitNotify is a GitHub activity and incident bot. It can email each person a digest twice a day: what's broken and theirs to fix, reviews waiting on them, and their PRs with changes requested. GitNotify doesn't send those emails itself. **This small Worker, deployed into your own Cloudflare account, sends them from your own domain.** You own the mail, the addresses and the bill (usually nothing).

```mermaid
flowchart LR
  G["GitNotify<br/>(signs the request)"] -->|"POST /digest · HMAC · whose digest"| R["this relay<br/>in YOUR account"]
  R -->|"reader → address<br/>from YOUR config"| E["send_email binding<br/>YOUR domain"]
  E --> I["your team's inboxes"]
```

> **Who needs this?** Teams using a GitNotify **someone else hosts** (like the public GitNotify bot), who want email without that host paying for or seeing their mail. **If you run GitNotify yourself, you don't need a relay:** GitNotify can send with its own `send_email` binding, using `EMAIL_FROM`, `EMAIL_GUILDS` (your servers) and the `EMAIL_RECIPIENTS` secret.

**It is not an open relay.**
- GitNotify's request says only *whose* digest it is, as a GitHub login. The address always comes from this relay's own `RECIPIENTS`, never from the request.
- You can also list the addresses on the `send_email` binding, and then Cloudflare itself refuses any other address.
- Every request is signed with a secret only you and GitNotify hold. It is refused if it's older than 5 minutes or already seen, and each recipient gets at most `DAILY_CAP` emails a day.

## Free or paid: pick how your team receives mail

| | **Free** (Workers Free plan) | **Paid** (Workers Paid plan) |
| --- | --- | --- |
| Who can receive | only **verified** addresses: each person clicks a verification link from Cloudflare once | **any** address |
| Cost | nothing | 3,000 emails a month included, then $0.35 per 1,000 (a team of 10 on two digests a day uses about 600) |
| Your domain | on Cloudflare DNS, with **Email Routing** turned on | on Cloudflare DNS, onboarded to **Email Service** (sending) |
| Binding | `allowed_destination_addresses` **required**: list the verified addresses | `allowed_destination_addresses` optional, but recommended |
| Good for | a small team with fixed members | teams that already pay, or change often |

> ⚠️ **Free mode:** turning on Email Routing **replaces your domain's MX records**. If your domain already receives mail elsewhere (Google Workspace, Microsoft 365…), use a **subdomain** such as `notify.your-domain.com` for Email Routing, so your real mail is untouched. Paid mode's sending setup doesn't take over your inbound mail.

Sources: [Email Service](https://developers.cloudflare.com/email-service/) · [pricing](https://developers.cloudflare.com/email-service/platform/pricing/) · [limits](https://developers.cloudflare.com/email-service/platform/limits/) · [send bindings](https://developers.cloudflare.com/email-service/configuration/send-bindings/)

## Set it up

1. **In Discord**, run `/digest email` (Manage Server). GitNotify shows you a **shared secret, once**. Keep it for step 3.
2. **Deploy this Worker** into your Cloudflare account. It's the `relay/` folder of the GitNotify repository, self-contained, with its own dependencies:
   ```sh
   git clone https://github.com/bts-io/gitnotify.git && cd gitnotify/cloud/relay
   bun install
   bunx wrangler deploy          # creates the Worker and its SEEN KV namespace
   ```
   Or deploy it with one click, which copies this folder into your own GitHub account and creates the Worker and its KV namespace:

   [![Deploy to Cloudflare](https://deploy.workers.cloudflare.com/button)](https://deploy.workers.cloudflare.com/?url=https://github.com/bts-io/gitnotify/tree/main/cloud/relay)
3. **Give it its three settings as secrets** (they're in `.dev.vars.example`):
   ```sh
   bunx wrangler secret put GITNOTIFY_SECRET     # the secret from step 1
   bunx wrangler secret put RECIPIENTS           # {"github-login":"them@your-domain.com", ...}
   bunx wrangler secret put FROM                 # gitnotify@your-domain.com
   ```
   `RECIPIENTS` maps each person's **GitHub login** (the one they linked with `/link` in Discord) to their address. People not listed never get email.
4. **Lock it down (required for Free, recommended for Paid):** in `wrangler.jsonc`, list the same addresses on the binding, then deploy again:
   ```jsonc
   "send_email": [{ "name": "EMAIL", "allowed_destination_addresses": ["them@your-domain.com"] }]
   ```
5. **Back in Discord:** run `/digest email url: https://gitnotify-email-relay.<you>.workers.dev`. GitNotify sends a signed test, and the person who ran it gets an "email digests work" email. Then each person turns on their own with `/digest me … via: email`.

## What it sends

The **Ember** theme (in `src/render.ts`): a dark, amber-accented digest with count tiles and one section each for **broken** (yours to fix), **waiting for your review**, **your PRs with changes requested**, and **fixed since the last digest**. There's a plain-text part for every email.
- **Content:** titles, logins, repository names and run numbers only, never PR bodies or logs.
- **Safety:** everything from GitHub is HTML-escaped, and links only ever point to `https://github.com/`.
- **Restyling:** it's your fork, so change it as you like.

## Protocol (version 1)

```
POST /digest
X-GitNotify-Timestamp: <unix seconds>
X-GitNotify-Id:        <unique delivery id>
X-GitNotify-Signature: v1=<hex HMAC-SHA256(secret, "<timestamp>.<id>.<raw body>")>

{ "version": 1, "kind": "digest" | "test", "reader": "<github login>", "tz": "Europe/Berlin",
  "slot": <ms>, "server": "<Discord server name>", "digest": { … see src/types.ts } }
```

| Answer | Meaning | GitNotify does |
| --- | --- | --- |
| `202` | sent | done |
| `401` | bad signature or stale timestamp | stops, and asks an admin to check the secret |
| `404` | the reader has no address in `RECIPIENTS` | tells that person to ask an admin |
| `409` | already handled (replay) | nothing |
| `429` | daily cap reached | skips this one |
| `502` | Cloudflare refused the send (reason included, never the address) | retries later, then pauses email |

`GET /` answers `{"service":"gitnotify-email-relay"}`.

## Develop

```sh
cd relay && bun install
bun run check && bun run test     # types, tests (in workerd); lint runs from the repository root: bunx biome ci .
```

`src/index.ts` holds the checks and the send, `src/render.ts` the Ember HTML and text, `src/types.ts` the protocol, and `tests/` the signature, replay, allowlist, cap and escaping tests.
